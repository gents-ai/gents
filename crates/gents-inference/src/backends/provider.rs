use anyhow::{Context, Result};
use net::http::Client;
use serde::Deserialize;
use tracing::Instrument;

use gents_documents::AdvertisedModel;

pub use gents_loop::backend_provider::BackendProviderKind;

pub trait BackendProviderOauthExt {
    fn oauth_provider(self) -> Option<&'static str>;
    fn canonical_oauth_endpoint(self, endpoint: &str) -> String;
}

impl BackendProviderOauthExt for BackendProviderKind {
    fn oauth_provider(self) -> Option<&'static str> {
        match self {
            Self::ChatGptCodex => Some(crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER),
            Self::XaiGrokOAuth => Some(crate::clients::xai_grok::XAI_OAUTH_PROVIDER),
            Self::GoogleAiUltra => Some(crate::auth::google_refresh::GOOGLE_AI_ULTRA_PROVIDER),
            Self::ClaudeCliSubscription => Some(crate::auth::claude::CLAUDE_OAUTH_PROVIDER),
            Self::ClaudeGateway => Some(crate::claude_gateway_login::CLAUDE_GATEWAY_PROVIDER),
            _ => None,
        }
    }

    fn canonical_oauth_endpoint(self, endpoint: &str) -> String {
        use crate::auth::credential::normalize_broker_endpoint;
        match self {
            Self::ClaudeCliSubscription => "https://api.anthropic.com".to_owned(),
            Self::ChatGptCodex => normalize_broker_endpoint(
                &crate::clients::chatgpt_codex::normalize_endpoint(endpoint),
            ),
            Self::XaiGrokOAuth => {
                normalize_broker_endpoint(&crate::clients::xai_grok::normalize_endpoint(endpoint))
            }
            _ => normalize_broker_endpoint(endpoint),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{provider} model discovery failed at {url}: {status} {body}")]
pub struct ModelDiscoveryHttpError {
    pub provider: String,
    pub url: String,
    pub status: u16,
    pub body: String,
}

impl ModelDiscoveryHttpError {
    pub fn in_chain(error: &anyhow::Error) -> Option<&Self> {
        error.chain().find_map(|cause| cause.downcast_ref::<Self>())
    }

    pub fn is_auth(&self) -> bool {
        matches!(self.status, 401 | 403)
    }

    pub fn is_client_version_gate(&self) -> bool {
        self.status == 426
    }
}

fn provider_display_name(kind: BackendProviderKind) -> &'static str {
    match kind {
        BackendProviderKind::OpenAiCompatible => "OpenAI-compatible",
        BackendProviderKind::Vllm => "vLLM",
        BackendProviderKind::OpenRouter => "OpenRouter",
        BackendProviderKind::ChatGptCodex => "ChatGPT Codex",
        BackendProviderKind::XaiGrokOAuth => "Grok / xAI OAuth",
        BackendProviderKind::GoogleAiUltra => "Google AI Ultra plan",
        BackendProviderKind::ClaudeCliSubscription => "Claude CLI subscription",
        BackendProviderKind::AnthropicApiKey => "Anthropic API key",
        BackendProviderKind::AnthropicCompatible => "Anthropic-compatible",
        BackendProviderKind::ClaudeBedrock => "Amazon Bedrock",
        BackendProviderKind::ClaudeVertex => "Google Vertex AI",
        BackendProviderKind::ClaudeFoundry => "Microsoft Foundry",
        BackendProviderKind::ClaudeAnthropicAws => "Claude Platform on AWS",
        BackendProviderKind::ClaudeMantle => "Amazon Bedrock (Mantle)",
        BackendProviderKind::ClaudeGoogleCloud => "Claude Platform on Google Cloud",
        BackendProviderKind::ClaudeGateway => "Claude gateway",
    }
}

const MODEL_DISCOVERY_PATH: &str = "/models";
const XAI_GROK_MODEL_DISCOVERY_PATH: &str = "/models-v2";
const CLAUDE_MODELS_BASE: &str = gents_documents::inference_defaults::ANTHROPIC_API_ENDPOINT;

fn claude_models_base(endpoint: &str) -> String {
    if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        endpoint.trim_end_matches('/').to_string()
    } else {
        CLAUDE_MODELS_BASE.to_string()
    }
}

#[derive(Deserialize)]
struct OpenAiModelsResponse {
    #[serde(default)]
    data: Vec<OpenAiModelRecord>,
    #[serde(default)]
    models: Vec<ChatGptCodexModelRecord>,
}

#[derive(Deserialize)]
struct OpenAiModelRecord {
    id: Option<String>,
    model: Option<String>,
    #[serde(rename = "modelId")]
    model_id: Option<String>,
    name: Option<String>,
    #[serde(rename = "contextWindow")]
    context_window: Option<i64>,
    max_model_len: Option<i64>,
    context_length: Option<i64>,
    top_provider: Option<OpenRouterModelProvider>,
    display_name: Option<String>,
    max_input_tokens: Option<i64>,
    max_tokens: Option<i64>,
    capabilities: Option<serde_json::Value>,
    reasoning_efforts: Option<Vec<ReasoningLevelEntry>>,
    supported_reasoning_levels: Option<Vec<ReasoningLevelEntry>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ReasoningLevelEntry {
    Name(String),
    Object { effort: String },
}

impl ReasoningLevelEntry {
    fn as_str(&self) -> &str {
        match self {
            Self::Name(value) | Self::Object { effort: value } => value.as_str(),
        }
    }
}

fn parse_reasoning_efforts(
    entries: &[ReasoningLevelEntry],
) -> Vec<gents_documents::inference_defaults::ReasoningEffort> {
    entries
        .iter()
        .filter_map(|entry| {
            gents_documents::inference_defaults::ReasoningEffort::parse(entry.as_str()).ok()
        })
        .collect()
}

#[derive(Deserialize)]
struct OpenRouterModelProvider {
    max_completion_tokens: Option<i64>,
}

impl OpenAiModelRecord {
    fn identifier(self, kind: BackendProviderKind) -> Option<String> {
        let ordered = if kind == BackendProviderKind::XaiGrokOAuth {
            [self.model, self.model_id, self.id]
        } else {
            [self.id, self.model, self.model_id]
        };
        ordered
            .into_iter()
            .flatten()
            .find(|value| !value.trim().is_empty())
            .map(|value| value.trim().to_string())
    }

    fn into_advertised(self, kind: BackendProviderKind, xai_api: bool) -> Option<AdvertisedModel> {
        let reasoning_efforts = if kind.uses_messages_wire() {
            self.capabilities.as_ref().map(|caps| {
                ["low", "medium", "high", "xhigh", "max"]
                    .into_iter()
                    .filter(|effort| caps["effort"][*effort]["supported"].as_bool() == Some(true))
                    .filter_map(|effort| {
                        gents_documents::inference_defaults::ReasoningEffort::parse(effort).ok()
                    })
                    .collect()
            })
        } else if xai_api {
            Some(
                self.capabilities
                    .as_ref()
                    .and_then(|caps| caps["reasoning_effort"].as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(|effort| {
                        gents_documents::inference_defaults::ReasoningEffort::parse(effort).ok()
                    })
                    .collect(),
            )
        } else {
            self.reasoning_efforts
                .as_deref()
                .or(self.supported_reasoning_levels.as_deref())
                .map(parse_reasoning_efforts)
        };
        let (name, context_window) = (
            if matches!(
                kind,
                BackendProviderKind::XaiGrokOAuth | BackendProviderKind::OpenRouter
            ) {
                self.name.clone()
            } else if kind.uses_messages_wire() {
                self.display_name.clone()
            } else {
                None
            },
            if kind == BackendProviderKind::XaiGrokOAuth {
                self.context_window
            } else if kind == BackendProviderKind::OpenRouter || xai_api {
                self.context_length
            } else if matches!(
                kind,
                BackendProviderKind::OpenAiCompatible | BackendProviderKind::Vllm
            ) {
                self.max_model_len
            } else if kind.uses_messages_wire() {
                self.max_input_tokens
            } else {
                None
            },
        );
        let max_output_tokens = if kind == BackendProviderKind::OpenRouter {
            self.top_provider
                .as_ref()
                .and_then(|provider| provider.max_completion_tokens)
                .filter(|value| *value > 0)
        } else if kind.uses_messages_wire() {
            self.max_tokens.filter(|value| *value > 0)
        } else {
            None
        };
        let model_name = self.identifier(kind)?;
        let display_name = name
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty() && value != &model_name);
        Some(AdvertisedModel {
            model_name,
            display_name,
            context_window: context_window.filter(|value| *value > 0),
            max_context_window: None,
            max_output_tokens,
            reasoning_efforts,
        })
    }
}

#[derive(Deserialize)]
struct ChatGptCodexModelRecord {
    slug: Option<String>,
    id: Option<String>,
    name: Option<String>,
    model: Option<String>,
    display_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_i64_tolerant")]
    context_window: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_optional_i64_tolerant")]
    max_context_window: Option<i64>,
    supported_reasoning_levels: Option<Vec<ReasoningLevelEntry>>,
}

fn deserialize_optional_i64_tolerant<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?.and_then(|value| value.as_i64()))
}

impl ChatGptCodexModelRecord {
    fn identifier(self) -> Option<String> {
        [self.slug, self.id, self.name, self.model]
            .into_iter()
            .flatten()
            .find(|value| !value.trim().is_empty())
            .map(|value| value.trim().to_string())
    }

    fn into_advertised(self) -> Option<AdvertisedModel> {
        let display_name = self.display_name.clone();
        let context_window = self.context_window.filter(|v| *v > 0);
        let max_context_window = self
            .max_context_window
            .filter(|value| *value > 0)
            .filter(|value| context_window.is_some_and(|default| *value >= default));
        let reasoning_efforts = self
            .supported_reasoning_levels
            .as_deref()
            .map(parse_reasoning_efforts);
        let model_name = self.identifier()?;
        Some(AdvertisedModel {
            model_name,
            display_name,
            context_window,
            max_context_window,
            max_output_tokens: None,
            reasoning_efforts,
        })
    }
}

/// A Claude platform has no model listing every platform serves, so its probe asks whether
/// the endpoint answers at all: any response below a server error is reachable. The
/// credential is checked by the first request, not here, so no secret is sent.
async fn probe_platform_reachability(
    client: &Client,
    kind: BackendProviderKind,
    endpoint: &str,
) -> Result<Vec<AdvertisedModel>> {
    let url = endpoint.trim_end_matches('/');
    let provider_name = provider_display_name(kind);
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("reaching {provider_name} at {url}"))?;
    let status = response.status();
    if status.is_server_error() {
        return Err(ModelDiscoveryHttpError {
            provider: provider_name.to_string(),
            url: url.to_string(),
            status: status.as_u16(),
            body: String::new(),
        }
        .into());
    }
    Ok(Vec::new())
}

pub(crate) fn models_discovery_url(kind: BackendProviderKind, endpoint: &str) -> String {
    let base = match kind {
        BackendProviderKind::ChatGptCodex => {
            crate::clients::chatgpt_codex::normalize_endpoint(endpoint)
        }
        BackendProviderKind::XaiGrokOAuth => crate::clients::xai_grok::normalize_endpoint(endpoint),
        BackendProviderKind::ClaudeCliSubscription => claude_models_base(endpoint),
        _ => endpoint.trim_end_matches('/').to_string(),
    };
    let discovery_path = if kind == BackendProviderKind::XaiGrokOAuth {
        XAI_GROK_MODEL_DISCOVERY_PATH
    } else {
        MODEL_DISCOVERY_PATH
    };
    format!("{base}{discovery_path}")
}

pub async fn discover_models(
    client: &Client,
    kind: BackendProviderKind,
    endpoint: &str,
    api_key: Option<&str>,
    oauth_credential: Option<&crate::auth::credential::OAuthCredential>,
    client_version: Option<&str>,
) -> Result<Vec<AdvertisedModel>> {
    if kind.is_claude_platform() || kind == BackendProviderKind::AnthropicCompatible {
        return probe_platform_reachability(client, kind, endpoint).await;
    }
    if kind == BackendProviderKind::GoogleAiUltra {
        if oauth_credential.is_none() {
            anyhow::bail!(
                "Google AI Ultra model discovery requires an OAuthCredential document; run `gents accounts login google` for the node DID first"
            );
        }
        return Ok(google_ai_ultra_advertised_models());
    }
    let xai_api = kind == BackendProviderKind::OpenAiCompatible
        && crate::backends::setup::is_xai_api_endpoint(endpoint);
    let models_url = models_discovery_url(kind, endpoint);
    let provider_name = provider_display_name(kind);
    async {
        let mut request = client.get(&models_url);
        if kind == BackendProviderKind::ChatGptCodex {
            let Some(credential) = oauth_credential else {
                tracing::Span::current().record("failure_class", "auth");
                anyhow::bail!(
                    "ChatGPT Codex model discovery requires an OAuthCredential document; run `gents accounts login codex` for the node DID first"
                );
            };
            request = request.bearer_auth(&credential.access_token);
            let headers = match crate::clients::chatgpt_codex::build_chatgpt_codex_headers(
                credential.account_id.as_deref(),
                credential.is_fedramp,
                client_version,
            ) {
                Ok(headers) => headers,
                Err(error) => {
                    tracing::Span::current().record("failure_class", "auth");
                    return Err(error);
                }
            };
            for (name, value) in headers {
                if let Some(name) = name {
                    request = request.header(name, value);
                }
            }
            request = request.query(&[(
                "client_version",
                crate::clients::chatgpt_codex::chatgpt_codex_client_version(client_version),
            )]);
        } else if kind == BackendProviderKind::XaiGrokOAuth {
            let Some(credential) = oauth_credential else {
                tracing::Span::current().record("failure_class", "auth");
                anyhow::bail!(
                    "Grok OAuth model discovery requires an OAuthCredential document; run `gents accounts login grok` for the node DID first"
                );
            };
            request = request.bearer_auth(&credential.access_token);
            let headers = match crate::clients::xai_grok::build_xai_grok_oauth_headers(client_version) {
                Ok(headers) => headers,
                Err(error) => {
                    tracing::Span::current().record("failure_class", "auth");
                    return Err(error);
                }
            };
            for (name, value) in headers {
                if let Some(name) = name {
                    request = request.header(name, value);
                }
            }
        } else if kind == BackendProviderKind::ClaudeCliSubscription {
            let Some(credential) = oauth_credential else {
                tracing::Span::current().record("failure_class", "auth");
                anyhow::bail!(
                    "Claude subscription model discovery requires an OAuthCredential document; run `gents accounts login claude --node-did <did>` for the node DID first"
                );
            };
            request = request
                .bearer_auth(&credential.access_token)
                .header(
                    "anthropic-version",
                    gents_claude::profile::ANTHROPIC_VERSION,
                )
                .header("anthropic-beta", gents_claude::betas::OAUTH)
                .query(&[("limit", "100")]);
        } else if kind == BackendProviderKind::AnthropicApiKey {
            if let Some(api_key) = api_key {
                request = request.bearer_auth(api_key);
            }
            request = request
                .header(
                    "anthropic-version",
                    gents_claude::profile::ANTHROPIC_VERSION,
                )
                .query(&[("limit", "100")]);
        } else if let Some(api_key) = api_key {
            request = request.bearer_auth(api_key);
        }
        for (name, value) in crate::trace_context::current_trace_context_headers() {
            let Ok(name) = net::http::header::HeaderName::from_bytes(name.as_bytes()) else {
                continue;
            };
            let Ok(value) = net::http::header::HeaderValue::from_str(&value) else {
                continue;
            };
            request = request.header(name, value);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                tracing::Span::current().record("failure_class", "transport");
                return Err(error).with_context(|| {
                    format!("querying {provider_name} models endpoint {models_url}")
                });
            }
        };
        let status = response.status();
        tracing::Span::current().record("http_status", status.as_u16() as i64);
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "<unreadable body>".to_string());
        if !status.is_success() {
            tracing::Span::current().record("failure_class", "http_status");
            return Err(ModelDiscoveryHttpError {
                provider: provider_name.to_string(),
                url: models_url.to_string(),
                status: status.as_u16(),
                body: truncate_probe_body(&body),
            }
            .into());
        }

        let models: OpenAiModelsResponse = match serde_json::from_str(&body) {
            Ok(models) => models,
            Err(error) => {
                tracing::Span::current().record("failure_class", "decode");
                return Err(error).with_context(|| {
                    format!(
                        "decoding {} model discovery response from {}: {}",
                        provider_name,
                        models_url,
                        truncate_probe_body(&body)
                    )
                });
            }
        };

        let openai_models = models
            .data
            .into_iter()
            .filter_map(|model| model.into_advertised(kind, xai_api));
        let chatgpt_codex_models = models
            .models
            .into_iter()
            .filter_map(ChatGptCodexModelRecord::into_advertised);
        let mut models = Vec::new();
        for model in openai_models.chain(chatgpt_codex_models) {
            if !models.iter().any(|advertised: &AdvertisedModel| {
                advertised.model_name == model.model_name
            }) {
                models.push(model);
            }
        }
        tracing::Span::current().record("model_count", models.len() as i64);
        Ok(models)
    }
    .instrument(tracing::info_span!(
        "backend.model_discovery",
        provider_kind = %kind,
        endpoint = %endpoint,
        has_api_key = api_key.is_some(),
        http_status = tracing::field::Empty,
        model_count = tracing::field::Empty,
        failure_class = tracing::field::Empty,
    ))
    .await
}

pub fn google_ai_ultra_advertised_models() -> Vec<AdvertisedModel> {
    gents_loop::google_interactions_wire::GOOGLE_AI_ULTRA_MODELS
        .iter()
        .map(|model| AdvertisedModel {
            model_name: model.id.to_owned(),
            display_name: Some(model.display_name.to_owned()),
            context_window: Some(model.context_window),
            max_context_window: None,
            max_output_tokens: Some(model.max_output_tokens),
            reasoning_efforts: Some(
                model
                    .thinking_levels
                    .iter()
                    .filter_map(|effort| {
                        gents_documents::inference_defaults::ReasoningEffort::parse(effort).ok()
                    })
                    .collect(),
            ),
        })
        .collect()
}

pub fn truncate_probe_body(body: &str) -> String {
    const LIMIT: usize = 256;
    if body.len() <= LIMIT {
        return body.to_string();
    }
    let mut end = LIMIT;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &body[..end])
}

#[cfg(test)]
mod tests;
