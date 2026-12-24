use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;

use crate::backends::provider::{BackendProviderKind, BackendProviderOauthExt};
use crate::clients::claude_subscription::{ApiKeyBearer, ClaudeSubscriptionClient};
use crate::clients::inference_http::SessionTaggingHttpClient;
use crate::clients::openai_chat::OpenAiChatClient;
use crate::clients::openai_responses::OpenAiResponsesClient;
use crate::clients::provider_http::ProviderHttpClient;
use crate::clients::xai_grok::CapturingXaiGrokOAuthHttpClient;
use crate::rendered_request::RenderedRequestCapturingHttpClient;
use crate::resolved::ResolvedAgent;
use gents_loop::openai_responses_wire::ResponsesDialect;
use gents_loop::provider::http::Uri;
use gents_loop::rendered_request::transport::replay_issuer_for_destination;

type Captured = RenderedRequestCapturingHttpClient<ProviderHttpClient>;

pub enum BackendClient {
    OpenAiChatCompletions(OpenAiChatClient<SessionTaggingHttpClient<Captured>>),
    OpenAiResponses(OpenAiResponsesClient<SessionTaggingHttpClient<Captured>>),
    OpenRouter(OpenAiChatClient<SessionTaggingHttpClient<Captured>>),
    ChatGptCodex(
        OpenAiResponsesClient<
            crate::clients::chatgpt_codex::ChatGptCodexHttpClient<
                crate::auth::credential::RuntimeBearer,
                Captured,
            >,
        >,
    ),
    XaiGrokChatCompletions(OpenAiChatClient<CapturingXaiGrokOAuthHttpClient>),
    XaiGrokResponses(OpenAiResponsesClient<CapturingXaiGrokOAuthHttpClient>),
    GoogleAiUltra(
        crate::clients::google_interactions::GoogleInteractionsClient<
            crate::clients::google_interactions::CapturingGoogleInteractionsHttpClient,
        >,
    ),
    ClaudeSubscription(ClaudeSubscriptionClient<crate::auth::credential::RuntimeBearer>),
    /// A Messages client with a static credential: the Anthropic API key, or a
    /// Claude platform backend, whose route names its provider kind.
    AnthropicApiKey(ClaudeSubscriptionClient<ApiKeyBearer>),
}

impl BackendClient {
    pub fn replay_issuer(&self) -> Result<Option<gents_loop::claude_messages_body::ReplayIssuer>> {
        let destination = match self {
            Self::OpenAiChatCompletions(client) => client.destination().clone(),
            Self::OpenAiResponses(client) => client.destination().clone(),
            Self::OpenRouter(client) => client.destination().clone(),
            Self::ChatGptCodex(client) => client.destination().clone(),
            Self::XaiGrokChatCompletions(client) => client.destination().clone(),
            Self::XaiGrokResponses(client) => client.destination().clone(),
            Self::GoogleAiUltra(client) => client.destination().clone(),
            Self::ClaudeSubscription(_) => return claude_subscription_replay_issuer(),
            Self::AnthropicApiKey(client) => client.route.issuer_uri()?.parse()?,
        };
        Ok(replay_issuer_for_destination(
            self.provider_family(),
            &destination,
        ))
    }

    /// Other accounts a refused request can be reissued on at once: the pool's size, none for a single account.
    pub fn account_hops(&self) -> u32 {
        match self {
            Self::ClaudeSubscription(client) if client.rotation.is_some() => {
                u32::try_from(client.accounts.len()).unwrap_or(u32::MAX)
            }
            _ => 0,
        }
    }

    pub fn provider_family(&self) -> &'static str {
        match self {
            Self::OpenAiChatCompletions(_) | Self::OpenAiResponses(_) => {
                BackendProviderKind::OpenAiCompatible.as_str()
            }
            Self::OpenRouter(_) => BackendProviderKind::OpenRouter.as_str(),
            Self::ChatGptCodex(_) => BackendProviderKind::ChatGptCodex.as_str(),
            Self::XaiGrokChatCompletions(_) | Self::XaiGrokResponses(_) => {
                BackendProviderKind::XaiGrokOAuth.as_str()
            }
            Self::GoogleAiUltra(_) => BackendProviderKind::GoogleAiUltra.as_str(),
            Self::ClaudeSubscription(_) => BackendProviderKind::ClaudeCliSubscription.as_str(),
            Self::AnthropicApiKey(client) => client
                .route
                .platform_kind
                .unwrap_or(BackendProviderKind::AnthropicApiKey)
                .as_str(),
        }
    }
}

pub fn claude_subscription_replay_issuer(
) -> Result<Option<gents_loop::claude_messages_body::ReplayIssuer>> {
    Ok(replay_issuer_for_destination(
        BackendProviderKind::ClaudeCliSubscription.as_str(),
        &Uri::from_static(crate::clients::claude_messages::MESSAGES_URI),
    ))
}

fn api_key_http(
    cache: &Arc<crate::usage_observation::UsageCache>,
    node: &Arc<EmbeddedNode>,
    account: Option<crate::usage_observation::UsageAccount>,
    client: net::http::Client,
) -> SessionTaggingHttpClient<Captured> {
    let http = match account {
        Some(account) => ProviderHttpClient::with_usage(
            client,
            crate::usage_observation::UsageReporter::new(cache.clone(), node.clone(), account),
        ),
        None => ProviderHttpClient::new(client),
    };
    SessionTaggingHttpClient::new(RenderedRequestCapturingHttpClient::new(http))
}

/// OAuth-branch construction hits DefraDB for the agent's `OAuthCredential`
/// and is bounded by `build_timeout` so a wedged lookup cannot hang startup.
pub async fn build_backend_client(
    cache: Arc<crate::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    agent: &ResolvedAgent,
    api_key: &str,
    build_timeout: Duration,
) -> Result<BackendClient> {
    build_client(
        cache,
        node,
        ClientSettings {
            node_did: agent.node_did(),
            caller: &agent.agent_did,
            backend_id: agent.backend_id.as_deref(),
            backend_provider_kind: agent.backend_provider_kind,
            backend_endpoint: &agent.backend_endpoint,
            backend_auth: &agent.backend_auth,
            openai_wire_api: agent.openai_wire_api,
            service_tier: agent.service_tier,
            claude_platform: agent.claude_platform.as_ref(),
            client_version: agent.client_version.as_deref(),
            account: crate::usage_observation::UsageAccount::for_agent(agent),
        },
        api_key,
        build_timeout,
        ProviderHttpClient::credential_client,
    )
    .await
}

/// Build the same transport for a caller-authorized profile without granting
/// an agent identity. The caller must recheck both selected documents first.
pub async fn build_profile_client(
    cache: Arc<crate::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    backend: &gents_documents::InferenceBackend,
    profile: &gents_documents::InferenceProfile,
    caller: &str,
    connect_timeout: Duration,
) -> Result<BackendClient> {
    build_profile_client_with_http(
        cache,
        node,
        backend,
        profile,
        caller,
        connect_timeout,
        ProviderHttpClient::credential_client_builder,
    )
    .await
}

pub(crate) async fn build_profile_client_with_http(
    cache: Arc<crate::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    backend: &gents_documents::InferenceBackend,
    profile: &gents_documents::InferenceProfile,
    caller: &str,
    connect_timeout: Duration,
    http: fn() -> net::Result<net::http::ClientBuilder>,
) -> Result<BackendClient> {
    let api_key = if backend.auth.uses_node_oauth()
        || matches!(
            backend.auth,
            gents_documents::BackendAuth::Credential { .. }
        ) {
        None
    } else {
        backend.auth.resolve_api_key()?
    };
    build_client(
        cache,
        node,
        ClientSettings {
            node_did: &backend.node_did,
            caller,
            backend_id: Some(&backend.backend_id),
            backend_provider_kind: backend.provider_kind,
            backend_endpoint: &backend.endpoint,
            backend_auth: &backend.auth,
            openai_wire_api: gents_loop::openai_wire::OpenAiWireApi::effective_for_provider(
                backend.provider_kind,
                backend.openai_wire_api,
            ),
            service_tier: profile.service_tier,
            claude_platform: backend.claude_platform.as_ref(),
            client_version: backend.client_version.as_deref(),
            account: Some(crate::usage_observation::UsageAccount::for_backend(
                &backend.node_did,
                backend,
            )),
        },
        api_key.as_deref().unwrap_or("no-key"),
        connect_timeout,
        || http()?.connect_timeout(connect_timeout).build(),
    )
    .await
}

struct ClientSettings<'a> {
    node_did: &'a str,
    caller: &'a str,
    backend_id: Option<&'a str>,
    backend_provider_kind: BackendProviderKind,
    backend_endpoint: &'a str,
    backend_auth: &'a gents_documents::BackendAuth,
    openai_wire_api: gents_loop::openai_wire::OpenAiWireApi,
    service_tier: Option<crate::resolved::ServiceTier>,
    claude_platform: Option<&'a gents_documents::ClaudePlatform>,
    client_version: Option<&'a str>,
    account: Option<crate::usage_observation::UsageAccount>,
}

async fn build_client<F>(
    cache: Arc<crate::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    settings: ClientSettings<'_>,
    api_key: &str,
    build_timeout: Duration,
    credential_client: F,
) -> Result<BackendClient>
where
    F: FnOnce() -> net::Result<net::http::Client>,
{
    let resolved_auth = crate::auth::credential::resolve_runtime_backend_auth(
        &node,
        settings.node_did,
        settings.backend_provider_kind,
        settings.backend_endpoint,
        settings.backend_auth,
    )
    .await?;
    let resolved_key = if matches!(
        settings.backend_auth,
        gents_documents::BackendAuth::Credential { .. }
    ) {
        Some(
            resolved_auth
                .resolve_api_key()?
                .unwrap_or_else(|| "no-key".to_owned()),
        )
    } else {
        None
    };
    let api_key = resolved_key.as_deref().unwrap_or(api_key);
    match settings.backend_provider_kind {
        BackendProviderKind::OpenAiCompatible | BackendProviderKind::Vllm => {
            let build_context = format!(
                "building OpenAI-compatible completion client for agent {}",
                settings.caller
            );
            let http = api_key_http(&cache, &node, settings.account, credential_client()?);
            if settings.openai_wire_api == gents_loop::openai_wire::OpenAiWireApi::ChatCompletions {
                let client = OpenAiChatClient::new(api_key, settings.backend_endpoint, http)
                    .with_context(|| build_context.clone())?;
                Ok(BackendClient::OpenAiChatCompletions(client))
            } else {
                let client = OpenAiResponsesClient::new(
                    api_key,
                    settings.backend_endpoint,
                    http,
                    Default::default(),
                    ResponsesDialect::OpenAi,
                )
                .with_context(|| build_context.clone())?
                .with_service_tier(settings.service_tier);
                Ok(BackendClient::OpenAiResponses(client))
            }
        }
        BackendProviderKind::OpenRouter => {
            let build_context = format!(
                "building OpenRouter completion client for agent {}",
                settings.caller
            );
            let client = OpenAiChatClient::openrouter(
                api_key,
                settings.backend_endpoint,
                api_key_http(&cache, &node, settings.account, credential_client()?),
            )
            .with_context(|| build_context.clone())?;
            Ok(BackendClient::OpenRouter(client))
        }
        BackendProviderKind::ChatGptCodex => {
            let client = nuclei::time::timeout(
                build_timeout,
                crate::clients::chatgpt_codex::build_responses_client(
                    cache.clone(),
                    node,
                    settings.node_did,
                    settings.backend_auth.oauth_account_ref(),
                    settings.backend_endpoint,
                    settings.service_tier,
                    settings.client_version,
                ),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "timed out after {build_timeout:?} building the ChatGPT Codex completion client"
                )
            })
            .and_then(|result| result)
            .with_context(|| {
                format!(
                    "building ChatGPT Codex completion client for agent {}",
                    settings.caller
                )
            })?;
            Ok(BackendClient::ChatGptCodex(client))
        }
        BackendProviderKind::XaiGrokOAuth => {
            let build_context = format!(
                "building Grok OAuth completion client for agent {}",
                settings.caller
            );
            let timeout_error = || {
                anyhow::anyhow!(
                    "timed out after {build_timeout:?} building the Grok OAuth completion client"
                )
            };
            if settings.openai_wire_api == gents_loop::openai_wire::OpenAiWireApi::ChatCompletions {
                let client = nuclei::time::timeout(
                    build_timeout,
                    crate::clients::xai_grok::build_chat_completions_client(
                        node,
                        settings.node_did,
                        settings.backend_auth.oauth_account_ref(),
                        settings.backend_endpoint,
                        settings.client_version,
                    ),
                )
                .await
                .map_err(|_| timeout_error())
                .and_then(|result| result)
                .with_context(|| build_context.clone())?;
                Ok(BackendClient::XaiGrokChatCompletions(client))
            } else {
                let client = nuclei::time::timeout(
                    build_timeout,
                    crate::clients::xai_grok::build_responses_client(
                        node,
                        settings.node_did,
                        settings.backend_auth.oauth_account_ref(),
                        settings.backend_endpoint,
                        settings.client_version,
                    ),
                )
                .await
                .map_err(|_| timeout_error())
                .and_then(|result| result)
                .with_context(|| build_context.clone())?;
                Ok(BackendClient::XaiGrokResponses(client))
            }
        }
        BackendProviderKind::GoogleAiUltra => {
            let client = nuclei::time::timeout(
                build_timeout,
                crate::clients::google_interactions::build_google_interactions_client(
                    cache.clone(),
                    node,
                    settings.node_did,
                    settings.backend_auth.oauth_account_ref(),
                    settings.backend_endpoint,
                    settings.client_version,
                ),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "timed out after {build_timeout:?} building the Google AI Ultra completion client"
                )
            })
            .and_then(|result| result)
            .with_context(|| {
                format!(
                    "building Google AI Ultra completion client for agent {}",
                    settings.caller
                )
            })?;
            Ok(BackendClient::GoogleAiUltra(client))
        }
        BackendProviderKind::ClaudeCliSubscription => {
            let build = async {
                match settings.backend_auth {
                    gents_documents::BackendAuth::NodeOAuthPool { allow_overage } => {
                        crate::clients::claude_subscription::ClaudeSubscriptionClient::build_pool(
                            cache.clone(),
                            node,
                            settings.node_did,
                            *allow_overage,
                        )
                        .await
                    }
                    auth => {
                        crate::clients::claude_subscription::ClaudeSubscriptionClient::build(
                            cache.clone(),
                            node,
                            settings.node_did,
                            auth.oauth_account_ref(),
                        )
                        .await
                    }
                }
            };
            let client = nuclei::time::timeout(build_timeout, build)
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "timed out after {build_timeout:?} building the Claude subscription completion client"
                )
            })
            .and_then(|result| result)
            .with_context(|| {
                format!(
                    "building Claude subscription completion client for agent {}",
                    settings.caller
                )
            })?;
            Ok(BackendClient::ClaudeSubscription(client))
        }
        BackendProviderKind::AnthropicApiKey => {
            let usage = settings
                .account
                .map(|account| crate::usage_observation::UsageReporter::new(cache, node, account));
            Ok(BackendClient::AnthropicApiKey(
                crate::clients::claude_subscription::ClaudeSubscriptionClient::with_api_key(
                    settings.node_did,
                    api_key.to_owned(),
                    usage,
                ),
            ))
        }
        BackendProviderKind::AnthropicCompatible => Ok(BackendClient::AnthropicApiKey(
            crate::clients::claude_subscription::ClaudeSubscriptionClient::with_platform(
                settings.node_did,
                settings.backend_id.unwrap_or(""),
                ApiKeyBearer::new(api_key.to_owned()),
                crate::clients::claude_messages::ClaudeRoute::compatible(settings.backend_endpoint),
            ),
        )),
        BackendProviderKind::ClaudeGateway
        | BackendProviderKind::ClaudeFoundry
        | BackendProviderKind::ClaudeAnthropicAws
        | BackendProviderKind::ClaudeMantle
        | BackendProviderKind::ClaudeBedrock
        | BackendProviderKind::ClaudeVertex
        | BackendProviderKind::ClaudeGoogleCloud => {
            let kind = settings.backend_provider_kind;
            let endpoint = settings.backend_endpoint;
            let platform = settings.claude_platform;
            let built = match &resolved_auth {
                gents_documents::BackendAuth::AwsCredentials {
                    access_key_id,
                    secret_access_key,
                    session_token,
                } => {
                    let credentials = gents_claude::sigv4::Credentials::new(
                        access_key_id,
                        secret_access_key,
                        session_token.as_deref(),
                    )?;
                    crate::clients::claude_messages::ClaudeRoute::platform_signed(
                        kind,
                        endpoint,
                        platform,
                        Arc::new(gents_claude::sigv4::Signer::new(credentials)),
                    )
                    .map(|route| {
                        (
                            route,
                            crate::clients::claude_subscription::ApiKeyBearer::new(String::new()),
                        )
                    })
                    .map_err(anyhow::Error::from)
                }
                gents_documents::BackendAuth::GoogleCredentials { credentials_json } => {
                    let credentials =
                        Arc::new(crate::clients::claude_messages::GoogleCredentials::parse(
                            credentials_json,
                        )?);
                    crate::clients::claude_messages::ClaudeRoute::platform(
                        kind, endpoint, platform, "",
                    )
                    .map(|route| {
                        (
                            route.with_quota_project(credentials.quota_project()),
                            crate::clients::claude_subscription::ApiKeyBearer::google(
                                crate::clients::claude_messages::GoogleTokenSource::new(
                                    credentials,
                                ),
                            ),
                        )
                    })
                    .map_err(anyhow::Error::from)
                }
                gents_documents::BackendAuth::NodeOAuth { account_ref } => {
                    // A gateway signed in with `gents accounts login claude-gateway`.
                    let canonical_endpoint = kind.canonical_oauth_endpoint(endpoint);
                    let resolved = crate::auth::http::resolve_runtime_oauth_bearer(
                        &node,
                        settings.node_did,
                        crate::claude_gateway_login::CLAUDE_GATEWAY_PROVIDER,
                        &canonical_endpoint,
                        crate::auth::credential::OAuthRefreshKind::Gateway,
                        crate::claude_gateway_login::CLAUDE_GATEWAY_PRODUCT,
                        account_ref.as_deref(),
                    )
                    .await?;
                    crate::clients::claude_messages::ClaudeRoute::platform(
                        kind, endpoint, platform, "",
                    )
                    .map(|route| {
                        (
                            route.with_signed_in_gateway(),
                            crate::clients::claude_subscription::ApiKeyBearer::account(
                                resolved.bearer,
                            ),
                        )
                    })
                    .map_err(anyhow::Error::from)
                }
                _ => crate::clients::claude_messages::ClaudeRoute::platform(
                    kind, endpoint, platform, api_key,
                )
                .map(|route| {
                    (
                        route,
                        crate::clients::claude_subscription::ApiKeyBearer::new(api_key),
                    )
                })
                .map_err(anyhow::Error::from),
            };
            let (route, bearer) = built.with_context(|| {
                format!(
                    "building the {kind} completion client for agent {}",
                    settings.caller
                )
            })?;
            Ok(BackendClient::AnthropicApiKey(
                crate::clients::claude_subscription::ClaudeSubscriptionClient::with_platform(
                    settings.node_did,
                    settings.backend_id.unwrap_or(""),
                    bearer,
                    route,
                ),
            ))
        }
    }
}

#[macro_export]
macro_rules! with_backend_client {
    ($client:expr, |$c:ident| $body:expr) => {
        match $client {
            $crate::llm::backend_client::BackendClient::OpenAiChatCompletions($c) => $body,
            $crate::llm::backend_client::BackendClient::OpenAiResponses($c) => $body,
            $crate::llm::backend_client::BackendClient::OpenRouter($c) => $body,
            $crate::llm::backend_client::BackendClient::ChatGptCodex($c) => $body,
            $crate::llm::backend_client::BackendClient::XaiGrokChatCompletions($c) => $body,
            $crate::llm::backend_client::BackendClient::XaiGrokResponses($c) => $body,
            $crate::llm::backend_client::BackendClient::GoogleAiUltra($c) => $body,
            $crate::llm::backend_client::BackendClient::ClaudeSubscription($c) => $body,
            $crate::llm::backend_client::BackendClient::AnthropicApiKey($c) => $body,
        }
    };
}
pub use with_backend_client;

#[cfg(test)]
mod usage_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::credential::BearerSource;
    use gents_store::identity::KeyIdentity;

    async fn test_node() -> Arc<EmbeddedNode> {
        Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        )
    }

    pub(super) fn test_agent(
        kind: BackendProviderKind,
        wire_api: gents_loop::openai_wire::OpenAiWireApi,
    ) -> ResolvedAgent {
        let identity = KeyIdentity::load_or_create(
            std::env::temp_dir().join(format!("backend-client-table-{}.key", uuid::Uuid::new_v4())),
            None,
        )
        .unwrap();
        let mut agent = crate::test_support::resolved_agent(Arc::new(identity), None);
        agent.backend_provider_kind = kind;
        agent.openai_wire_api = wire_api;
        agent.backend_endpoint = "http://127.0.0.1:1/v1".to_string();
        agent
    }

    pub(super) fn held_test_agent(
        db: &gents_store::test_support::TestStore,
        binding: &gents_protocol::agent_identity::AgentIdentityBinding,
        kind: BackendProviderKind,
        wire_api: gents_loop::openai_wire::OpenAiWireApi,
    ) -> ResolvedAgent {
        let mut agent =
            crate::test_support::resolved_agent(db.node_identity.clone(), Some(binding.clone()));
        agent.backend_provider_kind = kind;
        agent.openai_wire_api = wire_api;
        agent.backend_endpoint = "http://127.0.0.1:1/v1".to_owned();
        agent
    }

    #[nuclei::test]
    async fn each_openai_shaped_provider_kind_yields_the_expected_client_variant() {
        let node = test_node().await;

        let chat = test_agent(
            BackendProviderKind::OpenAiCompatible,
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        );
        let client = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &chat,
            "key",
            Duration::from_secs(1),
        )
        .await
        .expect("chat completions client builds without I/O");
        assert!(matches!(&client, BackendClient::OpenAiChatCompletions(_)));
        assert_eq!(
            client.provider_family(),
            BackendProviderKind::OpenAiCompatible.as_str()
        );
        let chat_issuer = client
            .replay_issuer()
            .expect("built chat URI")
            .expect("route");

        let responses = test_agent(
            BackendProviderKind::OpenAiCompatible,
            gents_loop::openai_wire::OpenAiWireApi::Responses,
        );
        let client = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &responses,
            "key",
            Duration::from_secs(1),
        )
        .await
        .expect("responses client builds without I/O");
        assert!(matches!(&client, BackendClient::OpenAiResponses(_)));
        assert_eq!(
            client.provider_family(),
            BackendProviderKind::OpenAiCompatible.as_str()
        );
        let responses_issuer = client
            .replay_issuer()
            .expect("built Responses URI")
            .expect("route");
        assert_eq!(chat_issuer.family, responses_issuer.family);
        assert_ne!(chat_issuer.endpoint, responses_issuer.endpoint);

        let mut openrouter = test_agent(
            BackendProviderKind::OpenRouter,
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        );
        openrouter.backend_endpoint = "https://openrouter.ai/api/v1".to_string();
        let client = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &openrouter,
            "key",
            Duration::from_secs(1),
        )
        .await
        .expect("openrouter client builds without I/O");
        assert!(matches!(&client, BackendClient::OpenRouter(_)));
        assert_eq!(
            client.provider_family(),
            BackendProviderKind::OpenRouter.as_str()
        );
    }

    #[nuclei::test]
    async fn a_refused_endpoint_keeps_its_query_credential_out_of_the_error_chain() {
        use gents_loop::openai_wire::OpenAiWireApi::{ChatCompletions, Responses};
        let node = test_node().await;
        for (kind, wire_api) in [
            (BackendProviderKind::OpenAiCompatible, ChatCompletions),
            (BackendProviderKind::OpenAiCompatible, Responses),
            (BackendProviderKind::OpenRouter, ChatCompletions),
            (BackendProviderKind::ChatGptCodex, Responses),
            (BackendProviderKind::XaiGrokOAuth, ChatCompletions),
            (BackendProviderKind::XaiGrokOAuth, Responses),
        ] {
            let mut agent = test_agent(kind, wire_api);
            agent.backend_endpoint = "api.test/v1?api_key=sk-query-secret/".to_owned();
            let error = build_backend_client(
                std::sync::Arc::default(),
                node.clone(),
                &agent,
                "key",
                Duration::from_secs(1),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("{kind:?} {wire_api:?} built a client"));
            for rendered in [format!("{error:#}"), format!("{error:?}")] {
                assert!(
                    !rendered.contains("sk-query-secret") && !rendered.contains("api.test"),
                    "{kind:?} {wire_api:?}: {rendered}"
                );
                assert!(rendered.contains(&agent.agent_did), "{rendered}");
            }
        }
    }

    #[nuclei::test]
    async fn anthropic_api_key_builds_a_key_messages_client_without_io() {
        let node = test_node().await;
        let agent = test_agent(
            BackendProviderKind::AnthropicApiKey,
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        );
        let client = build_backend_client(
            std::sync::Arc::default(),
            node,
            &agent,
            "placeholder-key",
            Duration::from_secs(1),
        )
        .await
        .expect("key client builds without I/O");
        assert!(matches!(&client, BackendClient::AnthropicApiKey(_)));
        assert_eq!(client.provider_family(), "AnthropicApiKey");
        let issuer = client.replay_issuer().expect("built URI").expect("route");
        let sign_in = claude_subscription_replay_issuer()
            .expect("sign-in URI")
            .expect("route");
        assert_eq!(issuer.family, "AnthropicApiKey");
        assert_eq!(issuer.endpoint, sign_in.endpoint);
    }

    #[nuclei::test]
    async fn anthropic_compatible_builds_a_key_messages_client_on_its_endpoint() {
        let node = test_node().await;
        let mut agent = test_agent(
            BackendProviderKind::AnthropicCompatible,
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        );
        agent.backend_endpoint = "https://api.z.ai/api/anthropic".into();
        let client = build_backend_client(
            std::sync::Arc::default(),
            node,
            &agent,
            "placeholder-key",
            Duration::from_secs(1),
        )
        .await
        .expect("compatible key client builds without I/O");
        let BackendClient::AnthropicApiKey(messages) = &client else {
            panic!("expected an Anthropic Messages client");
        };
        assert_eq!(client.provider_family(), "AnthropicCompatible");
        assert_eq!(
            messages.route.issuer_uri().unwrap(),
            "https://api.z.ai/api/anthropic/v1/messages?beta=true"
        );
        let issuer = client.replay_issuer().expect("built URI").expect("route");
        assert_eq!(issuer.family, "AnthropicCompatible");
        assert!(
            issuer.endpoint.contains("https://api.z.ai"),
            "{}",
            issuer.endpoint
        );
    }

    #[nuclei::test]
    async fn every_buildable_platform_yields_a_messages_client_on_its_own_route() {
        let node = test_node().await;
        for (kind, endpoint, settings) in [
            (
                BackendProviderKind::ClaudeGateway,
                "https://gateway.example",
                None,
            ),
            (
                BackendProviderKind::ClaudeFoundry,
                "https://my-resource.services.ai.azure.com/anthropic/",
                Some(("resource", "my-resource")),
            ),
            (
                BackendProviderKind::ClaudeMantle,
                "https://bedrock-mantle.us-west-2.api.aws/anthropic",
                Some(("region", "us-west-2")),
            ),
        ] {
            let mut agent = test_agent(
                kind,
                gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
            );
            agent.backend_endpoint = endpoint.to_owned();
            agent.backend_id = Some("platform".into());
            agent.claude_platform = settings.map(|(field, value)| {
                serde_json::from_value(serde_json::json!({ field: value })).unwrap()
            });
            let client = build_backend_client(
                std::sync::Arc::default(),
                node.clone(),
                &agent,
                "placeholder-key",
                Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|error| panic!("{kind}: {error:#}"));
            assert!(
                matches!(&client, BackendClient::AnthropicApiKey(_)),
                "{kind}"
            );
            assert_eq!(client.provider_family(), kind.as_str());
            let issuer = client.replay_issuer().expect("built URI").expect("route");
            assert_eq!(issuer.family, kind.as_str());
            let first_party = replay_issuer_for_destination(
                "AnthropicApiKey",
                &Uri::from_static(crate::clients::claude_messages::MESSAGES_URI),
            )
            .unwrap();
            assert_ne!(issuer.endpoint, first_party.endpoint, "{kind}");
        }
    }

    async fn seed_oauth_credential(
        node: &std::sync::Arc<EmbeddedNode>,
        agent: &ResolvedAgent,
        provider: &str,
    ) {
        seed_oauth_account(node, agent, provider, None).await;
    }

    async fn seed_oauth_account(
        node: &std::sync::Arc<EmbeddedNode>,
        agent: &ResolvedAgent,
        provider: &str,
        account_ref: Option<&str>,
    ) {
        let node_did = agent.node_did();
        let original = crate::auth::credential::oauth_credential_id(node_did, provider);
        let credential = crate::auth::credential::OAuthCredential {
            doc_id: None,
            credential_id: match account_ref {
                Some(account_ref) => format!("{original}:{account_ref}"),
                None => original,
            },
            node_did: node_did.to_string(),
            provider: provider.to_string(),
            access_token: format!("access-{}", account_ref.unwrap_or("original")),
            refresh_token: "refresh-token".to_string(),
            id_token: None,
            account_id: None,
            chatgpt_plan_type: None,
            is_fedramp: false,
            access_token_expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
            last_refresh: None,
            enabled: true,
            account_ref: account_ref.map(str::to_string),
            connected_at: None,
            provider_account_key: None,
            label: None,
            dpop_key: None,
            dpop_nonce: None,
        };
        crate::auth::credential::upsert_oauth_credential(node, &credential)
            .await
            .expect("test OAuthCredential must persist");
    }

    #[nuclei::test]
    async fn backend_account_reference_builds_with_its_own_account() {
        let db = gents_documents::test_support::SignedHome::start(
            "backend-client",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let binding = crate::test_support::default_agent(&db).await;
        let node = db.node.clone();
        for (kind, wire, provider) in [
            (
                BackendProviderKind::ChatGptCodex,
                gents_loop::openai_wire::OpenAiWireApi::Responses,
                crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
            ),
            (
                BackendProviderKind::XaiGrokOAuth,
                gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
                crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
            ),
            (
                BackendProviderKind::XaiGrokOAuth,
                gents_loop::openai_wire::OpenAiWireApi::Responses,
                crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
            ),
            (
                BackendProviderKind::ClaudeCliSubscription,
                gents_loop::openai_wire::OpenAiWireApi::Responses,
                crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            ),
        ] {
            let mut agent = held_test_agent(&db, &binding, kind, wire);
            seed_oauth_account(&node, &agent, provider, None).await;
            seed_oauth_account(&node, &agent, provider, Some("acct-b")).await;
            agent.backend_auth = gents_documents::BackendAuth::NodeOAuth {
                account_ref: Some("acct-b".into()),
            };
            let client = build_backend_client(
                std::sync::Arc::default(),
                node.clone(),
                &agent,
                "key",
                Duration::from_secs(5),
            )
            .await
            .unwrap_or_else(|error| panic!("{kind:?} {wire:?} with acct-b: {error:#}"));
            let built = match (&client, wire) {
                (BackendClient::ChatGptCodex(_), _) => BackendProviderKind::ChatGptCodex,
                (
                    BackendClient::XaiGrokChatCompletions(_),
                    gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
                )
                | (
                    BackendClient::XaiGrokResponses(_),
                    gents_loop::openai_wire::OpenAiWireApi::Responses,
                ) => BackendProviderKind::XaiGrokOAuth,
                (BackendClient::ClaudeSubscription(_), _) => {
                    BackendProviderKind::ClaudeCliSubscription
                }
                _ => panic!("{kind:?} {wire:?} built {}", client.provider_family()),
            };
            assert_eq!(built, kind);
            let acct_b = format!(
                "{}:acct-b",
                crate::auth::credential::oauth_credential_id(agent.node_did(), provider)
            );
            let bearer = crate::auth::credential::test_support::bound_bearer(&node, &acct_b)
                .unwrap_or_else(|| panic!("{kind:?} {wire:?} did not bind acct-b"));
            assert_eq!(bearer.current_bearer().await.unwrap(), "access-acct-b");
        }
    }

    #[nuclei::test]
    async fn two_profiles_on_two_accounts_are_served_by_their_own() {
        let db = gents_documents::test_support::SignedHome::start(
            "backend-client",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let binding = crate::test_support::default_agent(&db).await;
        let node = db.node.clone();
        for (kind, wire, provider) in [
            (
                BackendProviderKind::ChatGptCodex,
                gents_loop::openai_wire::OpenAiWireApi::Responses,
                crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
            ),
            (
                BackendProviderKind::XaiGrokOAuth,
                gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
                crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
            ),
            (
                BackendProviderKind::ClaudeCliSubscription,
                gents_loop::openai_wire::OpenAiWireApi::Responses,
                crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            ),
        ] {
            let on_a = held_test_agent(&db, &binding, kind, wire);
            seed_oauth_account(&node, &on_a, provider, None).await;
            seed_oauth_account(&node, &on_a, provider, Some("acct-b")).await;
            let mut on_b = on_a.clone();
            on_b.backend_auth = gents_documents::BackendAuth::NodeOAuth {
                account_ref: Some("acct-b".into()),
            };
            let original = crate::auth::credential::oauth_credential_id(on_a.node_did(), provider);
            for (agent, credential_id, token) in [
                (&on_a, original.clone(), "access-original"),
                (&on_b, format!("{original}:acct-b"), "access-acct-b"),
            ] {
                // The bearer is registered only while its client lives.
                let _client = build_backend_client(
                    std::sync::Arc::default(),
                    node.clone(),
                    agent,
                    "key",
                    Duration::from_secs(5),
                )
                .await
                .unwrap_or_else(|error| panic!("{kind:?} {credential_id}: {error:#}"));
                let bearer =
                    crate::auth::credential::test_support::bound_bearer(&node, &credential_id)
                        .unwrap_or_else(|| panic!("{kind:?} did not bind {credential_id}"));
                assert_eq!(bearer.current_bearer().await.unwrap(), token, "{kind:?}");
            }
        }
    }

    #[nuclei::test]
    async fn backend_account_reference_never_falls_back_to_the_original_account() {
        let db = gents_documents::test_support::SignedHome::start(
            "backend-client",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let binding = crate::test_support::default_agent(&db).await;
        let node = db.node.clone();
        let mut codex = held_test_agent(
            &db,
            &binding,
            BackendProviderKind::ChatGptCodex,
            gents_loop::openai_wire::OpenAiWireApi::Responses,
        );
        seed_oauth_credential(
            &node,
            &codex,
            crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
        )
        .await;
        codex.backend_auth = gents_documents::BackendAuth::NodeOAuth {
            account_ref: Some("acct-b".into()),
        };
        let error = build_backend_client(
            std::sync::Arc::default(),
            node,
            &codex,
            "key",
            Duration::from_secs(5),
        )
        .await
        .err()
        .expect("an account reference must not build with the original credential");
        let missing = crate::auth::credential::classify_chatgpt_auth_error(
            codex.node_did(),
            crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
            &crate::auth::credential::OAuthAuthProblem::Missing,
        );
        assert!(format!("{error:#}").contains(&missing), "{error:#}");
    }

    #[nuclei::test]
    async fn each_oauth_provider_kind_yields_the_expected_client_variant() {
        let db = gents_documents::test_support::SignedHome::start(
            "backend-client",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let binding = crate::test_support::default_agent(&db).await;
        let node = db.node.clone();

        let codex = held_test_agent(
            &db,
            &binding,
            BackendProviderKind::ChatGptCodex,
            gents_loop::openai_wire::OpenAiWireApi::Responses,
        );
        seed_oauth_credential(
            &node,
            &codex,
            crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
        )
        .await;
        let client = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &codex,
            "key",
            Duration::from_secs(5),
        )
        .await
        .expect("Codex client builds from the seeded credential without network I/O");
        assert!(matches!(&client, BackendClient::ChatGptCodex(_)));
        assert_eq!(
            client.provider_family(),
            BackendProviderKind::ChatGptCodex.as_str()
        );

        let xai_chat = held_test_agent(
            &db,
            &binding,
            BackendProviderKind::XaiGrokOAuth,
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        );
        seed_oauth_credential(
            &node,
            &xai_chat,
            crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
        )
        .await;
        let client = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &xai_chat,
            "key",
            Duration::from_secs(5),
        )
        .await
        .expect("Grok Chat Completions client builds without network I/O");
        assert!(matches!(&client, BackendClient::XaiGrokChatCompletions(_)));
        assert_eq!(
            client.provider_family(),
            BackendProviderKind::XaiGrokOAuth.as_str()
        );

        let xai_responses = held_test_agent(
            &db,
            &binding,
            BackendProviderKind::XaiGrokOAuth,
            gents_loop::openai_wire::OpenAiWireApi::Responses,
        );
        seed_oauth_credential(
            &node,
            &xai_responses,
            crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
        )
        .await;
        let client = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &xai_responses,
            "key",
            Duration::from_secs(5),
        )
        .await
        .expect("Grok Responses client builds without network I/O");
        assert!(matches!(&client, BackendClient::XaiGrokResponses(_)));
        assert_eq!(
            client.provider_family(),
            BackendProviderKind::XaiGrokOAuth.as_str()
        );

        let claude = held_test_agent(
            &db,
            &binding,
            BackendProviderKind::ClaudeCliSubscription,
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        );
        seed_oauth_credential(&node, &claude, crate::auth::claude::CLAUDE_OAUTH_PROVIDER).await;
        let client = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &claude,
            "key",
            Duration::from_secs(5),
        )
        .await
        .expect("Claude subscription client builds without network I/O");
        assert!(matches!(&client, BackendClient::ClaudeSubscription(_)));
        assert_eq!(
            client.provider_family(),
            BackendProviderKind::ClaudeCliSubscription.as_str()
        );
        assert_eq!(
            client
                .replay_issuer()
                .expect("built Claude URI")
                .unwrap()
                .family,
            BackendProviderKind::ClaudeCliSubscription.as_str()
        );
    }

    #[nuclei::test]
    async fn a_signed_in_gateway_builds_from_its_stored_account() {
        let db = gents_documents::test_support::SignedHome::start(
            "backend-client",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let binding = crate::test_support::default_agent(&db).await;
        let node = db.node.clone();
        let mut gateway = held_test_agent(
            &db,
            &binding,
            BackendProviderKind::ClaudeGateway,
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        );
        gateway.backend_endpoint = "https://gw.example".into();
        gateway.backend_auth = gents_documents::BackendAuth::NodeOAuth { account_ref: None };
        let missing = build_backend_client(
            std::sync::Arc::default(),
            node.clone(),
            &gateway,
            "no-key",
            Duration::from_secs(5),
        )
        .await
        .err()
        .expect("no gateway account yet");
        assert!(
            format!("{missing:#}").contains("accounts login claude-gateway"),
            "{missing:#}"
        );
        seed_oauth_credential(
            &node,
            &gateway,
            crate::claude_gateway_login::CLAUDE_GATEWAY_PROVIDER,
        )
        .await;
        let client = build_backend_client(
            std::sync::Arc::default(),
            node,
            &gateway,
            "no-key",
            Duration::from_secs(5),
        )
        .await
        .unwrap_or_else(|error| panic!("{error:#}"));
        assert_eq!(client.provider_family(), "ClaudeGateway");
        let BackendClient::AnthropicApiKey(client) = &client else {
            panic!("not a Messages client");
        };
        assert!(client.route.gateway_mark_from_token);
    }
}
