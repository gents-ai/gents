use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::backends::provider::BackendProviderKind;
use gents_documents::inference_defaults::ReasoningEffort;
use gents_documents::AdvertisedModel;
use gents_loop::openai_wire::OpenAiWireApi;

pub const INFERENCE_SETUP_CONTRACT_VERSION: u32 = 1;
pub const INFERENCE_DEFAULTS_VERSION: &str = "2026-09-25.1";

pub const OPENAI_ENDPOINT: &str = "https://api.openai.com/v1";
pub const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1";
pub const LOCAL_DEFAULT_ENDPOINT: &str = "http://127.0.0.1:11434/v1";
pub const GROK_ENDPOINT: &str = "https://cli-chat-proxy.grok.com/v1";
pub const CLAUDE_ENDPOINT: &str = "claude-cli://subscription";
pub const CODEX_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex";
pub const XAI_API_ENDPOINT: &str = "https://api.x.ai/v1";
pub const GOOGLE_AI_ULTRA_ENDPOINT: &str = gents_protocol::google_ai_ultra_oauth::BASE_URL;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum InferenceProviderId {
    #[serde(rename = "openai")]
    OpenAi,
    Anthropic,
    Grok,
    Google,
    Local,
    #[serde(rename = "openrouter")]
    OpenRouter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum InferenceAuthMethod {
    ChatGptOauth,
    ApiKey,
    ClaudeOauth,
    GrokOauth,
    GoogleAiUltraOauth,
    OptionalApiKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct InferenceProviderOption {
    pub id: InferenceProviderId,
    pub display_name: String,
    pub description: String,
    pub auth_methods: Vec<InferenceAuthMethod>,
    pub auth_options: Vec<InferenceAuthOption>,
    pub default_auth_method: InferenceAuthMethod,
    pub default_endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct InferenceAuthOption {
    pub method: InferenceAuthMethod,
    pub display_name: String,
    pub default_endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct InferenceSetupCatalog {
    pub contract_version: u32,
    pub defaults_version: String,
    pub providers: Vec<InferenceProviderOption>,
    pub execution_defaults: std::collections::BTreeMap<String, Option<i64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferenceConnectionSpec {
    pub backend_name: String,
    pub provider_kind: BackendProviderKind,
    pub openai_wire_api: Option<OpenAiWireApi>,
    pub endpoint: String,
    pub oauth_provider: Option<&'static str>,
    pub api_key_required: bool,
}

pub fn default_backend_name_for_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint.trim();
    if let Ok(uri) = trimmed.parse::<gents_loop::provider::http::Uri>() {
        if let Some(authority) = uri.authority() {
            let host = authority.host().trim();
            if !host.is_empty() {
                let default_port = match uri.scheme_str() {
                    Some(scheme) if scheme.eq_ignore_ascii_case("http") => Some(80),
                    Some(scheme) if scheme.eq_ignore_ascii_case("https") => Some(443),
                    _ => None,
                };
                return match authority.port_u16() {
                    Some(port) if default_port != Some(port) => format!("{host}:{port}"),
                    _ => host.to_owned(),
                };
            }
        }
    }
    "Local server".to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct RecommendedNumberControl {
    pub recommended: f64,
    pub min: f64,
    pub max: Option<f64>,
    pub step: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct RecommendedIntegerControl {
    pub recommended: i64,
    pub min: i64,
    pub max: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct RecommendedReasoningControl {
    pub recommended: ReasoningEffort,
    pub choices: Vec<ReasoningEffort>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct InferenceModelRecommendation {
    pub defaults_version: String,
    pub summary: String,
    pub context_window: Option<RecommendedIntegerControl>,
    pub max_output_tokens: Option<RecommendedIntegerControl>,
    pub temperature: Option<RecommendedNumberControl>,
    pub top_p: Option<RecommendedNumberControl>,
    pub reasoning_effort: Option<RecommendedReasoningControl>,
    pub max_concurrent: RecommendedIntegerControl,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct InferenceModelOption {
    /// Provider-advertised facts; unknown facts stay `None`.
    pub advertised: AdvertisedModel,
    /// Gents guidance, never presented as provider-advertised data.
    pub recommendation: InferenceModelRecommendation,
}

pub fn inference_setup_catalog() -> InferenceSetupCatalog {
    inference_setup_catalog_with_google(gents_protocol::google_ai_ultra_oauth::is_configured())
}

pub fn inference_setup_catalog_with_google(include_google: bool) -> InferenceSetupCatalog {
    use InferenceAuthMethod::*;
    use InferenceProviderId::*;

    let mut catalog = InferenceSetupCatalog {
        contract_version: INFERENCE_SETUP_CONTRACT_VERSION,
        defaults_version: INFERENCE_DEFAULTS_VERSION.to_string(),
        execution_defaults: [
            ("maxTurns", Some(crate::resolved::DEFAULT_MAX_TURNS as i64)),
            ("maxTotalTokens", None),
            (
                "maxInvalidToolCalls",
                Some(gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS as i64),
            ),
            (
                "repeatedToolFailureLimit",
                Some(gents_loop::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT as i64),
            ),
            (
                "maxRequestRetries",
                Some(gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES as i64),
            ),
            (
                "streamBatchMs",
                Some(crate::resolved::DEFAULT_STREAM_BATCH_MS as i64),
            ),
            (
                "streamLivenessSecs",
                Some(
                    gents_documents::inference_defaults::DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS
                        as i64,
                ),
            ),
            (
                "providerIdleSecs",
                Some(crate::resolved::DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS as i64),
            ),
            (
                "titleTimeoutSecs",
                Some(crate::resolved::DEFAULT_TITLE_TIMEOUT_SECS as i64),
            ),
            (
                "deadlineSecs",
                Some(gents_documents::inference_defaults::DEFAULT_DEADLINE_DURATION_SECS as i64),
            ),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect(),
        providers: vec![
            InferenceProviderOption {
                id: OpenAi,
                display_name: "OpenAI".into(),
                description: "Sign in with ChatGPT or use an OpenAI API key.".into(),
                auth_methods: vec![ChatGptOauth, ApiKey],
                auth_options: vec![
                    InferenceAuthOption {
                        method: ChatGptOauth,
                        display_name: "ChatGPT sign-in".into(),
                        default_endpoint: CODEX_ENDPOINT.into(),
                    },
                    InferenceAuthOption {
                        method: ApiKey,
                        display_name: "OpenAI API key".into(),
                        default_endpoint: OPENAI_ENDPOINT.into(),
                    },
                ],
                default_auth_method: ChatGptOauth,
                default_endpoint: CODEX_ENDPOINT.into(),
            },
            InferenceProviderOption {
                id: Anthropic,
                display_name: "Anthropic".into(),
                description: "Use a Claude Pro or Max subscription, or an Anthropic API key."
                    .into(),
                auth_methods: vec![ClaudeOauth, ApiKey],
                auth_options: vec![
                    InferenceAuthOption {
                        method: ClaudeOauth,
                        display_name: "Claude sign-in".into(),
                        default_endpoint: CLAUDE_ENDPOINT.into(),
                    },
                    InferenceAuthOption {
                        method: ApiKey,
                        display_name: "Anthropic API key".into(),
                        default_endpoint:
                            gents_documents::inference_defaults::ANTHROPIC_API_ENDPOINT.into(),
                    },
                ],
                default_auth_method: ClaudeOauth,
                default_endpoint: CLAUDE_ENDPOINT.into(),
            },
            InferenceProviderOption {
                id: Grok,
                display_name: "Grok".into(),
                description:
                    "Use SuperGrok, an eligible X Premium+ subscription, or an xAI API key.".into(),
                auth_methods: vec![GrokOauth, ApiKey],
                auth_options: vec![
                    InferenceAuthOption {
                        method: GrokOauth,
                        display_name: "Grok sign-in".into(),
                        default_endpoint: GROK_ENDPOINT.into(),
                    },
                    InferenceAuthOption {
                        method: ApiKey,
                        display_name: "xAI API key".into(),
                        default_endpoint: XAI_API_ENDPOINT.into(),
                    },
                ],
                default_auth_method: GrokOauth,
                default_endpoint: GROK_ENDPOINT.into(),
            },
            InferenceProviderOption {
                id: Local,
                display_name: "Local".into(),
                description: "Ollama, llama.cpp, vLLM, or another OpenAI-compatible server.".into(),
                auth_methods: vec![OptionalApiKey],
                auth_options: vec![InferenceAuthOption {
                    method: OptionalApiKey,
                    display_name: "Endpoint + optional key".into(),
                    default_endpoint: LOCAL_DEFAULT_ENDPOINT.into(),
                }],
                default_auth_method: OptionalApiKey,
                default_endpoint: LOCAL_DEFAULT_ENDPOINT.into(),
            },
            InferenceProviderOption {
                id: OpenRouter,
                display_name: "OpenRouter".into(),
                description: "Use one API key for OpenRouter's advertised models.".into(),
                auth_methods: vec![ApiKey],
                auth_options: vec![InferenceAuthOption {
                    method: ApiKey,
                    display_name: "OpenRouter API key".into(),
                    default_endpoint: OPENROUTER_ENDPOINT.into(),
                }],
                default_auth_method: ApiKey,
                default_endpoint: OPENROUTER_ENDPOINT.into(),
            },
        ],
    };
    if include_google {
        catalog.providers.insert(
            3,
            InferenceProviderOption {
                id: Google,
                display_name: "Google AI Ultra".into(),
                description: "Use Gemini 4 models on your personal Google AI Ultra plan.".into(),
                auth_methods: vec![GoogleAiUltraOauth],
                auth_options: vec![InferenceAuthOption {
                    method: GoogleAiUltraOauth,
                    display_name: "Sign in with Google (AI Ultra)".into(),
                    default_endpoint: GOOGLE_AI_ULTRA_ENDPOINT.into(),
                }],
                default_auth_method: GoogleAiUltraOauth,
                default_endpoint: GOOGLE_AI_ULTRA_ENDPOINT.into(),
            },
        );
    }
    catalog
}

pub fn connection_spec(
    provider: InferenceProviderId,
    auth: InferenceAuthMethod,
    endpoint: &str,
) -> Result<InferenceConnectionSpec> {
    use InferenceAuthMethod::*;
    use InferenceProviderId::*;

    let requested = endpoint.trim();
    let spec = match (provider, auth) {
        (OpenAi, ChatGptOauth) => InferenceConnectionSpec {
            backend_name: "ChatGPT".into(),
            provider_kind: BackendProviderKind::ChatGptCodex,
            openai_wire_api: Some(OpenAiWireApi::Responses),
            endpoint: if requested.is_empty() {
                CODEX_ENDPOINT
            } else {
                requested
            }
            .into(),
            oauth_provider: Some(crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER),
            api_key_required: false,
        },
        (OpenAi, ApiKey) => InferenceConnectionSpec {
            backend_name: "OpenAI".into(),
            provider_kind: BackendProviderKind::OpenAiCompatible,
            openai_wire_api: Some(OpenAiWireApi::Responses),
            endpoint: if requested.is_empty() {
                OPENAI_ENDPOINT
            } else {
                requested
            }
            .into(),
            oauth_provider: None,
            api_key_required: true,
        },
        (Anthropic, ClaudeOauth) => InferenceConnectionSpec {
            backend_name: "Anthropic".into(),
            provider_kind: BackendProviderKind::ClaudeCliSubscription,
            openai_wire_api: None,
            endpoint: if requested.is_empty() {
                CLAUDE_ENDPOINT
            } else {
                requested
            }
            .into(),
            oauth_provider: Some(crate::auth::claude::CLAUDE_OAUTH_PROVIDER),
            api_key_required: false,
        },
        (Anthropic, ApiKey) => {
            let fixed = gents_documents::inference_defaults::ANTHROPIC_API_ENDPOINT;
            anyhow::ensure!(
                requested.is_empty() || requested.trim_end_matches('/') == fixed,
                "the Anthropic API endpoint is fixed at {fixed}"
            );
            InferenceConnectionSpec {
                backend_name: "Anthropic API".into(),
                provider_kind: BackendProviderKind::AnthropicApiKey,
                openai_wire_api: None,
                endpoint: fixed.into(),
                oauth_provider: None,
                api_key_required: true,
            }
        }
        (Grok, GrokOauth) => InferenceConnectionSpec {
            backend_name: "Grok".into(),
            provider_kind: BackendProviderKind::XaiGrokOAuth,
            openai_wire_api: Some(OpenAiWireApi::ChatCompletions),
            endpoint: if requested.is_empty() {
                GROK_ENDPOINT
            } else {
                requested
            }
            .into(),
            oauth_provider: Some(crate::clients::xai_grok::XAI_OAUTH_PROVIDER),
            api_key_required: false,
        },
        (Grok, ApiKey) => InferenceConnectionSpec {
            backend_name: "xAI".into(),
            provider_kind: BackendProviderKind::OpenAiCompatible,
            openai_wire_api: Some(OpenAiWireApi::Responses),
            endpoint: if requested.is_empty() {
                XAI_API_ENDPOINT
            } else {
                requested
            }
            .into(),
            oauth_provider: None,
            api_key_required: true,
        },
        (Google, GoogleAiUltraOauth) => InferenceConnectionSpec {
            backend_name: "Google AI Ultra".into(),
            provider_kind: BackendProviderKind::GoogleAiUltra,
            openai_wire_api: None,
            endpoint: if requested.is_empty() {
                GOOGLE_AI_ULTRA_ENDPOINT
            } else {
                requested
            }
            .into(),
            oauth_provider: Some(crate::auth::google_refresh::GOOGLE_AI_ULTRA_PROVIDER),
            api_key_required: false,
        },
        (Local, OptionalApiKey) => {
            let effective = if requested.is_empty() {
                LOCAL_DEFAULT_ENDPOINT
            } else {
                requested
            };
            InferenceConnectionSpec {
                backend_name: default_backend_name_for_endpoint(effective),
                provider_kind: BackendProviderKind::OpenAiCompatible,
                openai_wire_api: Some(OpenAiWireApi::ChatCompletions),
                endpoint: effective.into(),
                oauth_provider: None,
                api_key_required: false,
            }
        }
        (OpenRouter, ApiKey) => InferenceConnectionSpec {
            backend_name: "OpenRouter".into(),
            provider_kind: BackendProviderKind::OpenRouter,
            openai_wire_api: Some(OpenAiWireApi::ChatCompletions),
            endpoint: if requested.is_empty() {
                OPENROUTER_ENDPOINT
            } else {
                requested
            }
            .into(),
            oauth_provider: None,
            api_key_required: true,
        },
        _ => anyhow::bail!("authentication method is incompatible with the selected provider"),
    };
    anyhow::ensure!(!spec.endpoint.trim().is_empty(), "endpoint is required");
    Ok(spec)
}

pub fn provider_selection_for_backend(
    provider_kind: BackendProviderKind,
    endpoint: &str,
) -> (InferenceProviderId, InferenceAuthMethod) {
    match provider_kind {
        BackendProviderKind::ChatGptCodex => (
            InferenceProviderId::OpenAi,
            InferenceAuthMethod::ChatGptOauth,
        ),
        BackendProviderKind::XaiGrokOAuth => {
            (InferenceProviderId::Grok, InferenceAuthMethod::GrokOauth)
        }
        BackendProviderKind::GoogleAiUltra => (
            InferenceProviderId::Google,
            InferenceAuthMethod::GoogleAiUltraOauth,
        ),
        BackendProviderKind::ClaudeCliSubscription => (
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
        ),
        // The setup vocabulary only picks a model recommendation, which Claude
        // models share on every platform; the platform settings live on the backend.
        BackendProviderKind::AnthropicApiKey
        | BackendProviderKind::AnthropicCompatible
        | BackendProviderKind::ClaudeBedrock
        | BackendProviderKind::ClaudeVertex
        | BackendProviderKind::ClaudeFoundry
        | BackendProviderKind::ClaudeAnthropicAws
        | BackendProviderKind::ClaudeMantle
        | BackendProviderKind::ClaudeGoogleCloud
        | BackendProviderKind::ClaudeGateway => {
            (InferenceProviderId::Anthropic, InferenceAuthMethod::ApiKey)
        }
        BackendProviderKind::OpenRouter => {
            (InferenceProviderId::OpenRouter, InferenceAuthMethod::ApiKey)
        }
        BackendProviderKind::OpenAiCompatible if is_openai_api_endpoint(endpoint) => {
            (InferenceProviderId::OpenAi, InferenceAuthMethod::ApiKey)
        }
        BackendProviderKind::OpenAiCompatible if is_xai_api_endpoint(endpoint) => {
            (InferenceProviderId::Grok, InferenceAuthMethod::ApiKey)
        }
        BackendProviderKind::OpenAiCompatible | BackendProviderKind::Vllm => (
            InferenceProviderId::Local,
            InferenceAuthMethod::OptionalApiKey,
        ),
    }
}

pub fn is_openai_api_endpoint(endpoint: &str) -> bool {
    gents_loop::openai_chat_wire::ChatDestination::for_base_url(endpoint)
        == gents_loop::openai_chat_wire::ChatDestination::HostedOpenAi
}

pub fn is_xai_api_endpoint(endpoint: &str) -> bool {
    endpoint
        .trim_end_matches('/')
        .eq_ignore_ascii_case(XAI_API_ENDPOINT)
}

/// For an `OpenAiCompatible` Responses backend at the xAI API endpoint, send
/// only an effort the model's advertised catalog lists: xAI rejects other
/// efforts with 400 for those models. Unknown support omits the effort too.
pub fn sent_reasoning_effort(
    kind: BackendProviderKind,
    wire: OpenAiWireApi,
    endpoint: &str,
    advertised: Option<&[ReasoningEffort]>,
    effort: Option<ReasoningEffort>,
) -> Option<ReasoningEffort> {
    if kind == BackendProviderKind::OpenAiCompatible
        && wire == OpenAiWireApi::Responses
        && is_xai_api_endpoint(endpoint)
    {
        effort.filter(|effort| advertised.is_some_and(|list| list.contains(effort)))
    } else {
        effort
    }
}

fn reasoning_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
        || model.contains("gpt-5")
        || model.contains("gpt-6")
        || model.contains("deepseek-r1")
}

pub(crate) struct ClaudeModelDefaults {
    pub(crate) context_window: i64,
    pub(crate) max_context_window: Option<i64>,
    pub(crate) max_output_tokens: i64,
    pub(crate) supported_efforts: Vec<ReasoningEffort>,
    pub(crate) default_effort: ReasoningEffort,
}

/// Fallback for catalog responses omitting capability metadata, derived from
/// `gents_claude::catalog`.
pub(crate) fn claude_model_defaults(model: &str) -> Option<ClaudeModelDefaults> {
    use ReasoningEffort::{High, Low, Max, Medium, XHigh};
    let entry = gents_claude::catalog::find(model)?;
    let ctx = entry.context?;
    let context_window = i64::try_from(ctx.window).unwrap_or(i64::MAX);
    let max_context_window = ctx
        .maximum_window
        .map(|limit| i64::try_from(limit).unwrap_or(i64::MAX));
    let max_output_tokens = i64::try_from(entry.max_output_tokens.upper).unwrap_or(i64::MAX);
    let mut supported_efforts = Vec::new();
    if entry.has("effort") {
        supported_efforts.extend([Low, Medium, High]);
        if entry.has("xhigh_effort") {
            supported_efforts.push(XHigh);
        }
        if entry.has("max_effort") {
            supported_efforts.push(Max);
        }
    }
    let default_effort = match entry.default_effort {
        Some("low") => Low,
        Some("medium") => Medium,
        Some("high") => High,
        Some("xhigh") => XHigh,
        Some("max") => Max,
        _ => High,
    };
    Some(ClaudeModelDefaults {
        context_window,
        max_context_window,
        max_output_tokens,
        supported_efforts,
        default_effort,
    })
}

/// Resolve Claude effort support once from authoritative advertised metadata,
/// falling back only to the reviewed exact-model table when metadata is absent.
/// `Some([])` is authoritative unsupported; unknown models are never guessed.
pub(crate) fn claude_supported_reasoning_efforts(
    model: &str,
    advertised: Option<&[ReasoningEffort]>,
) -> Option<Vec<ReasoningEffort>> {
    advertised
        .map(|values| values.to_vec())
        .or_else(|| claude_model_defaults(model).map(|defaults| defaults.supported_efforts))
}

pub fn recommendation_for_model(
    provider: InferenceProviderId,
    auth: InferenceAuthMethod,
    advertised: &AdvertisedModel,
) -> Result<InferenceModelRecommendation> {
    let spec = connection_spec(provider, auth, "")?;
    let is_reasoning = reasoning_model(&advertised.model_name);
    let is_claude = spec.provider_kind.uses_messages_wire();
    let is_codex = spec.provider_kind == BackendProviderKind::ChatGptCodex;
    let is_google = spec.provider_kind.uses_google_interactions_wire();
    let is_grok = provider == InferenceProviderId::Grok;
    let claude_defaults = is_claude
        .then(|| claude_model_defaults(&advertised.model_name))
        .flatten();
    let mut advertised = advertised.clone();
    if let Some(defaults) = &claude_defaults {
        if advertised.context_window.is_none() {
            advertised.context_window = Some(defaults.context_window);
            advertised.max_context_window = advertised
                .max_context_window
                .or(defaults.max_context_window);
        }
        advertised.max_output_tokens = advertised
            .max_output_tokens
            .or(Some(defaults.max_output_tokens));
    }

    let reasoning_effort = if is_claude {
        claude_supported_reasoning_efforts(
            &advertised.model_name,
            advertised.reasoning_efforts.as_deref(),
        )
        .map(|choices| {
            let default = claude_defaults
                .as_ref()
                .map(|defaults| defaults.default_effort)
                .unwrap_or(ReasoningEffort::High);
            (choices, default)
        })
        .and_then(|(choices, default)| {
            (!choices.is_empty()).then(|| RecommendedReasoningControl {
                recommended: if choices.contains(&default) {
                    default
                } else {
                    choices[0]
                },
                choices,
            })
        })
    } else if is_codex || is_google || is_reasoning {
        let choices = advertised.reasoning_efforts.clone().unwrap_or_else(|| {
            vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ]
        });
        (!choices.is_empty()).then(|| RecommendedReasoningControl {
            recommended: if choices.contains(&ReasoningEffort::Medium) {
                ReasoningEffort::Medium
            } else {
                choices[0]
            },
            choices,
        })
    } else {
        advertised
            .reasoning_efforts
            .clone()
            .filter(|choices| !choices.is_empty())
            .map(|choices| RecommendedReasoningControl {
                recommended: if choices.contains(&ReasoningEffort::Medium) {
                    ReasoningEffort::Medium
                } else {
                    choices[0]
                },
                choices,
            })
    };

    let supports_sampling = !is_claude && !is_codex && !is_google && !is_reasoning;
    let temperature = supports_sampling.then_some(RecommendedNumberControl {
        recommended: 0.7,
        min: 0.0,
        max: Some(2.0),
        step: 0.05,
    });
    let top_p = supports_sampling.then_some(RecommendedNumberControl {
        recommended: if is_grok { 0.95 } else { 1.0 },
        min: 0.0,
        max: Some(1.0),
        step: 0.05,
    });

    let summary = if is_claude && reasoning_effort.is_some() {
        "Anthropic model-specific thinking defaults; sampling is provider managed."
    } else if reasoning_effort.is_some() {
        "Gents recommends medium reasoning; sampling controls are hidden for this model."
    } else if is_claude {
        "Claude subscription uses the provider's sampling and thinking defaults."
    } else {
        "Gents recommends a balanced sampling preset; the provider remains authoritative."
    };

    Ok(InferenceModelRecommendation {
        defaults_version: INFERENCE_DEFAULTS_VERSION.into(),
        summary: summary.into(),
        context_window: advertised
            .context_window
            .map(|value| RecommendedIntegerControl {
                recommended: value,
                min: 1,
                max: Some(
                    advertised
                        .max_context_window
                        .filter(|maximum| *maximum >= value)
                        .unwrap_or(value),
                ),
            }),
        max_output_tokens: advertised
            .max_output_tokens
            .map(|value| RecommendedIntegerControl {
                recommended: if is_claude { value.min(64_000) } else { value },
                min: 1,
                max: Some(value),
            }),
        temperature,
        top_p,
        reasoning_effort,
        max_concurrent: RecommendedIntegerControl {
            recommended: if provider == InferenceProviderId::Local {
                gents_documents::inference_defaults::DEFAULT_MAX_CONCURRENT
            } else {
                8
            },
            min: 1,
            max: None,
        },
    })
}

pub fn model_option(
    provider: InferenceProviderId,
    auth: InferenceAuthMethod,
    advertised: AdvertisedModel,
) -> Result<InferenceModelOption> {
    let recommendation = recommendation_for_model(provider, auth, &advertised)?;
    Ok(InferenceModelOption {
        advertised,
        recommendation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advertised(name: &str) -> AdvertisedModel {
        AdvertisedModel {
            model_name: name.into(),
            display_name: None,
            context_window: None,
            max_context_window: None,
            max_output_tokens: None,
            reasoning_efforts: None,
        }
    }

    #[test]
    fn sent_reasoning_effort_leaves_other_kinds_and_wires_alone() {
        for (kind, wire) in [
            (
                BackendProviderKind::OpenAiCompatible,
                OpenAiWireApi::ChatCompletions,
            ),
            (BackendProviderKind::OpenRouter, OpenAiWireApi::Responses),
        ] {
            assert_eq!(
                sent_reasoning_effort(
                    kind,
                    wire,
                    XAI_API_ENDPOINT,
                    Some(&[]),
                    Some(ReasoningEffort::Low)
                ),
                Some(ReasoningEffort::Low),
                "{kind:?} {wire:?}"
            );
        }
    }

    #[test]
    fn provider_catalog_is_versioned_and_owns_connection_defaults() {
        let catalog = inference_setup_catalog_with_google(false);
        assert_eq!(catalog.contract_version, 1);
        assert_eq!(catalog.defaults_version, INFERENCE_DEFAULTS_VERSION);
        assert_eq!(catalog.providers.len(), 5);
        let local = catalog
            .providers
            .iter()
            .find(|provider| provider.id == InferenceProviderId::Local)
            .unwrap();
        assert_eq!(local.default_endpoint, LOCAL_DEFAULT_ENDPOINT);
        assert_eq!(
            local.auth_methods,
            vec![InferenceAuthMethod::OptionalApiKey]
        );
    }

    #[test]
    fn recommended_concurrency_follows_the_lean_model() {
        use gents_lean_vocab::families::inference_setup_recommended_max_concurrent as family;
        let catalog = inference_setup_catalog_with_google(true);
        family::replay(|input: &family::Input<InferenceProviderId>| {
            let provider = catalog
                .providers
                .iter()
                .find(|provider| provider.id == input.provider)
                .expect("the catalog offers every modelled provider");
            let recommended = recommendation_for_model(
                provider.id,
                provider.default_auth_method,
                &advertised("test-model"),
            )
            .unwrap()
            .max_concurrent
            .recommended;
            u64::try_from(recommended).expect("a recommendation is positive")
        });
    }

    #[test]
    fn google_ai_ultra_catalog_entry_is_gated_on_client_configuration() {
        let without_google = inference_setup_catalog_with_google(false);
        assert!(without_google
            .providers
            .iter()
            .all(|provider| provider.id != InferenceProviderId::Google));

        let with_google = inference_setup_catalog_with_google(true);
        let google = with_google
            .providers
            .iter()
            .find(|provider| provider.id == InferenceProviderId::Google)
            .expect("Google AI Ultra provider option");
        assert_eq!(
            google.default_auth_method,
            InferenceAuthMethod::GoogleAiUltraOauth
        );
        assert_eq!(google.default_endpoint, GOOGLE_AI_ULTRA_ENDPOINT);

        let models = crate::backends::provider::google_ai_ultra_advertised_models();
        assert_eq!(models.len(), 5);
        let rec = recommendation_for_model(
            InferenceProviderId::Google,
            InferenceAuthMethod::GoogleAiUltraOauth,
            &models[0],
        )
        .expect("Google model recommendation");
        assert!(rec.temperature.is_none());
        assert!(rec.top_p.is_none());
        assert_eq!(rec.max_concurrent.recommended, 8);
        assert_eq!(
            rec.reasoning_effort.expect("reasoning choices").choices,
            vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::XHigh,
            ]
        );
    }

    #[test]
    fn claude_model_defaults_preserve_advertised_limits_and_supported_choices() {
        let mut model = advertised("claude-sonnet-5");
        model.context_window = Some(200_000);
        model.max_output_tokens = Some(32_000);
        model.reasoning_efforts = Some(vec![ReasoningEffort::Low, ReasoningEffort::High]);
        let value = recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
            &model,
        )
        .unwrap();
        assert_eq!(value.context_window.unwrap().recommended, 200_000);
        assert_eq!(value.max_output_tokens.unwrap().recommended, 32_000);
        assert_eq!(
            value.reasoning_effort.unwrap().choices,
            model.reasoning_efforts.unwrap()
        );
        assert!(claude_model_defaults("claude-unknown").is_none());
    }

    #[test]
    fn newly_advertised_claude_model_uses_exact_provider_efforts() {
        let mut model = advertised("claude-future-unreviewed");
        model.reasoning_efforts = Some(vec![ReasoningEffort::Low, ReasoningEffort::XHigh]);
        let value = recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
            &model,
        )
        .unwrap();
        assert_eq!(
            value.reasoning_effort.unwrap().choices,
            vec![ReasoningEffort::Low, ReasoningEffort::XHigh]
        );

        model.reasoning_efforts = None;
        assert!(recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
            &model,
        )
        .unwrap()
        .reasoning_effort
        .is_none());
    }

    #[test]
    fn local_models_use_generic_sampling_defaults() {
        let recommendation = recommendation_for_model(
            InferenceProviderId::Local,
            InferenceAuthMethod::OptionalApiKey,
            &advertised("local-test-model"),
        )
        .unwrap();
        assert_eq!(recommendation.temperature.unwrap().recommended, 0.7);
        assert_eq!(recommendation.top_p.unwrap().recommended, 1.0);
    }

    #[test]
    fn grok_has_provider_specific_sampling_without_changing_other_providers() {
        let grok = recommendation_for_model(
            InferenceProviderId::Grok,
            InferenceAuthMethod::GrokOauth,
            &advertised("grok-4.6"),
        )
        .unwrap();
        assert_eq!(grok.temperature.unwrap().recommended, 0.7);
        assert_eq!(grok.top_p.unwrap().recommended, 0.95);

        let openai = recommendation_for_model(
            InferenceProviderId::OpenAi,
            InferenceAuthMethod::ApiKey,
            &advertised("gpt-4.1"),
        )
        .unwrap();
        assert_eq!(openai.top_p.unwrap().recommended, 1.0);
    }

    #[test]
    fn codex_context_default_and_override_ceiling_remain_distinct() {
        let mut model = advertised("gpt-5.6-sol");
        model.context_window = Some(272_000);
        model.max_context_window = Some(872_000);
        let control = recommendation_for_model(
            InferenceProviderId::OpenAi,
            InferenceAuthMethod::ChatGptOauth,
            &model,
        )
        .unwrap()
        .context_window
        .unwrap();
        assert_eq!(control.recommended, 272_000);
        assert_eq!(control.max, Some(872_000));

        model.max_context_window = None;
        assert_eq!(
            recommendation_for_model(
                InferenceProviderId::OpenAi,
                InferenceAuthMethod::ChatGptOauth,
                &model,
            )
            .unwrap()
            .context_window
            .unwrap()
            .max,
            Some(272_000)
        );

        model.context_window = None;
        model.max_context_window = Some(872_000);
        assert!(recommendation_for_model(
            InferenceProviderId::OpenAi,
            InferenceAuthMethod::ChatGptOauth,
            &model,
        )
        .unwrap()
        .context_window
        .is_none());
    }

    #[test]
    fn provider_specific_controls_do_not_claim_unsupported_sampling() {
        let claude = recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
            &advertised("claude-sonnet-5"),
        )
        .unwrap();
        assert!(claude.temperature.is_none());
        assert!(claude.top_p.is_none());
        assert_eq!(
            claude.reasoning_effort.unwrap().recommended,
            ReasoningEffort::High
        );
        assert_eq!(claude.context_window.unwrap().recommended, 1_000_000);
        assert_eq!(claude.max_output_tokens.unwrap().max, Some(128_000));

        let codex = recommendation_for_model(
            InferenceProviderId::OpenAi,
            InferenceAuthMethod::ChatGptOauth,
            &advertised("gpt-5.5"),
        )
        .unwrap();
        assert!(codex.temperature.is_none());
        assert_eq!(
            codex.reasoning_effort.unwrap().recommended,
            ReasoningEffort::Medium
        );
    }

    #[test]
    fn opus_5_5_defaults_to_medium_effort() {
        let opus = recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
            &advertised("claude-opus-5-5"),
        )
        .unwrap();
        let effort = opus.reasoning_effort.unwrap();
        assert_eq!(effort.recommended, ReasoningEffort::Medium);
        assert!(effort.choices.contains(&ReasoningEffort::Max));
        assert_eq!(opus.context_window.unwrap().recommended, 1_000_000);
        assert_eq!(opus.max_output_tokens.unwrap().max, Some(128_000));
    }

    #[test]
    fn claude_catalog_fallback_preserves_maximum_window_and_authoritative_limits() {
        let sonnet = recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
            &advertised("claude-sonnet-4-6"),
        )
        .unwrap();
        let window = sonnet.context_window.unwrap();
        assert_eq!(window.recommended, 200_000);
        assert_eq!(window.max, Some(1_000_000));

        let mut authoritative = advertised("claude-sonnet-4-6");
        authoritative.context_window = Some(200_000);
        authoritative.max_context_window = None;
        let bounded = recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ClaudeOauth,
            &authoritative,
        )
        .unwrap();
        let bounded_window = bounded.context_window.unwrap();
        assert_eq!(bounded_window.recommended, 200_000);
        assert_eq!(bounded_window.max, Some(200_000));
    }

    #[test]
    fn gpt_6_models_are_reasoning_models() {
        let gpt6 = recommendation_for_model(
            InferenceProviderId::OpenAi,
            InferenceAuthMethod::ApiKey,
            &advertised("gpt-6-astra"),
        )
        .unwrap();
        assert!(gpt6.temperature.is_none());
        assert!(gpt6.reasoning_effort.is_some());
    }

    #[test]
    fn incompatible_provider_auth_pairs_fail_closed() {
        assert!(connection_spec(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::GrokOauth,
            ""
        )
        .is_err());
    }

    #[test]
    fn anthropic_key_backends_recover_an_api_key_contract() {
        let endpoint = gents_documents::inference_defaults::ANTHROPIC_API_ENDPOINT;
        assert_eq!(
            provider_selection_for_backend(BackendProviderKind::AnthropicApiKey, endpoint),
            (InferenceProviderId::Anthropic, InferenceAuthMethod::ApiKey)
        );
        let spec = connection_spec(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ApiKey,
            "",
        )
        .unwrap();
        assert_eq!(spec.provider_kind, BackendProviderKind::AnthropicApiKey);
        assert_eq!(spec.endpoint, endpoint);
        assert!(spec.api_key_required);
        assert_eq!(spec.oauth_provider, None);
        assert!(connection_spec(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ApiKey,
            "https://proxy.example.invalid/v1"
        )
        .is_err());

        let opus = recommendation_for_model(
            InferenceProviderId::Anthropic,
            InferenceAuthMethod::ApiKey,
            &advertised("claude-opus-5-5"),
        )
        .unwrap();
        assert_eq!(opus.context_window.unwrap().recommended, 1_000_000);
        assert_eq!(
            opus.reasoning_effort.unwrap().recommended,
            ReasoningEffort::Medium
        );

        assert_eq!(
            provider_selection_for_backend(
                BackendProviderKind::AnthropicCompatible,
                "https://api.z.ai/api/anthropic"
            ),
            (InferenceProviderId::Anthropic, InferenceAuthMethod::ApiKey)
        );
    }

    #[test]
    fn subscription_catalogs_expose_api_keys_through_their_existing_connection_contracts() {
        let catalog = inference_setup_catalog();
        for (id, subscription, subscription_endpoint, key_label, kind, key_endpoint) in [
            (
                InferenceProviderId::Anthropic,
                InferenceAuthMethod::ClaudeOauth,
                CLAUDE_ENDPOINT,
                "Anthropic API key",
                BackendProviderKind::AnthropicApiKey,
                gents_documents::inference_defaults::ANTHROPIC_API_ENDPOINT,
            ),
            (
                InferenceProviderId::Grok,
                InferenceAuthMethod::GrokOauth,
                GROK_ENDPOINT,
                "xAI API key",
                BackendProviderKind::OpenAiCompatible,
                XAI_API_ENDPOINT,
            ),
        ] {
            let provider = catalog
                .providers
                .iter()
                .find(|provider| provider.id == id)
                .unwrap();
            assert_eq!(
                provider.auth_methods,
                vec![subscription, InferenceAuthMethod::ApiKey]
            );
            assert_eq!(provider.default_auth_method, subscription);
            assert_eq!(provider.default_endpoint, subscription_endpoint);
            let key = provider
                .auth_options
                .iter()
                .find(|option| option.method == InferenceAuthMethod::ApiKey)
                .unwrap();
            assert_eq!(key.display_name, key_label);
            assert_eq!(key.default_endpoint, key_endpoint);
            let spec = connection_spec(provider.id, key.method, &key.default_endpoint).unwrap();
            assert_eq!(spec.provider_kind, kind);
            assert_eq!(spec.endpoint, key_endpoint);
            assert!(spec.api_key_required);
            assert!(spec.oauth_provider.is_none());
            assert_eq!(
                provider_selection_for_backend(spec.provider_kind, &spec.endpoint),
                (id, key.method)
            );
        }
    }

    #[test]
    fn grok_api_key_connects_to_the_xai_responses_endpoint() {
        let spec =
            connection_spec(InferenceProviderId::Grok, InferenceAuthMethod::ApiKey, "").unwrap();
        assert_eq!(spec.provider_kind, BackendProviderKind::OpenAiCompatible);
        assert_eq!(spec.openai_wire_api, Some(OpenAiWireApi::Responses));
        assert_eq!(spec.endpoint, XAI_API_ENDPOINT);
        assert!(spec.api_key_required);
        assert!(spec.oauth_provider.is_none());

        let explicit = connection_spec(
            InferenceProviderId::Grok,
            InferenceAuthMethod::ApiKey,
            "https://proxy.example/v1",
        )
        .unwrap();
        assert_eq!(explicit.endpoint, "https://proxy.example/v1");

        let oauth = connection_spec(
            InferenceProviderId::Grok,
            InferenceAuthMethod::GrokOauth,
            "",
        )
        .unwrap();
        assert_eq!(oauth.provider_kind, BackendProviderKind::XaiGrokOAuth);
        assert_eq!(oauth.endpoint, GROK_ENDPOINT);
        assert_eq!(
            oauth.oauth_provider,
            Some(crate::clients::xai_grok::XAI_OAUTH_PROVIDER)
        );
    }

    #[test]
    fn existing_xai_api_backends_recover_grok_api_key() {
        for endpoint in ["https://api.x.ai/v1", "https://api.x.ai/v1/"] {
            assert_eq!(
                provider_selection_for_backend(BackendProviderKind::OpenAiCompatible, endpoint),
                (InferenceProviderId::Grok, InferenceAuthMethod::ApiKey)
            );
        }
        let recommendation = recommendation_for_model(
            InferenceProviderId::Grok,
            InferenceAuthMethod::ApiKey,
            &advertised("grok-model"),
        )
        .unwrap();
        assert_eq!(recommendation.max_concurrent.recommended, 8);
        assert_eq!(recommendation.top_p.unwrap().recommended, 0.95);
    }

    #[test]
    fn existing_backends_recover_the_same_provider_contract() {
        assert_eq!(
            provider_selection_for_backend(
                BackendProviderKind::OpenAiCompatible,
                "https://api.openai.com/v1/"
            ),
            (InferenceProviderId::OpenAi, InferenceAuthMethod::ApiKey)
        );
        assert_eq!(
            provider_selection_for_backend(
                BackendProviderKind::OpenAiCompatible,
                "http://workstation-1:8000/v1"
            ),
            (
                InferenceProviderId::Local,
                InferenceAuthMethod::OptionalApiKey
            )
        );
    }

    #[test]
    fn local_connection_spec_derives_backend_name_from_endpoint_host() {
        let remote = connection_spec(
            InferenceProviderId::Local,
            InferenceAuthMethod::OptionalApiKey,
            "https://api.example.com/v1",
        )
        .unwrap();
        assert_eq!(remote.backend_name, "api.example.com");

        let default_local = connection_spec(
            InferenceProviderId::Local,
            InferenceAuthMethod::OptionalApiKey,
            "",
        )
        .unwrap();
        assert_eq!(default_local.backend_name, "127.0.0.1:11434");

        let custom_port = connection_spec(
            InferenceProviderId::Local,
            InferenceAuthMethod::OptionalApiKey,
            "http://workstation-1:8000/v1",
        )
        .unwrap();
        assert_eq!(custom_port.backend_name, "workstation-1:8000");
    }
}
