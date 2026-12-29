use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use serde_json::Value;

use gents_documents::inference_defaults::{
    DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_REQUEST_TIMEOUT_SECS,
};
use gents_documents::{InferenceBackend, InferenceProfile};
use gents_inference::admission::{BackendCallAdmission, BackendCallPools};
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::openai_wire::OpenAiWireApi;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

pub(crate) use gents_protocol::operations::pack::ModelBinding;

pub enum ModelTarget {
    ChatCompletions {
        url: String,
        api_key: Option<String>,
    },
    Native,
}

#[derive(Clone, Copy)]
enum Route {
    Chat,
    Native,
}

#[derive(Debug, thiserror::Error)]
pub enum ModelRouteError {
    #[error("native plugin models are runtime-only")]
    RuntimeOnly,
    #[error("no supported plugin model adapter on the executing node")]
    Unsupported,
}

impl ModelRouteError {
    pub fn is_runtime_only(error: &(dyn std::error::Error + 'static)) -> bool {
        matches!(
            gents_protocol::error_chain::find_source::<Self>(error),
            Some(Self::RuntimeOnly)
        )
    }
}

/// Canonical list of provider kinds supported by plugin model slots (matching
/// `model_route` under runtime execution).
pub const PLUGIN_SLOT_SUPPORTED_PROVIDERS: &[&str] = &[
    "OpenRouter",
    "OpenAiCompatible",
    "Vllm",
    "ChatGptCodex",
    "ClaudeCliSubscription",
    "AnthropicApiKey",
    "AnthropicCompatible",
];

fn model_route(
    kind: BackendProviderKind,
    wire: OpenAiWireApi,
    runtime: bool,
) -> Result<Route, ModelRouteError> {
    use BackendProviderKind::*;
    match kind {
        OpenRouter => Ok(Route::Chat),
        OpenAiCompatible | Vllm if wire == OpenAiWireApi::ChatCompletions => Ok(Route::Chat),
        OpenAiCompatible
        | Vllm
        | ChatGptCodex
        | ClaudeCliSubscription
        | AnthropicApiKey
        | AnthropicCompatible => runtime
            .then_some(Route::Native)
            .ok_or(ModelRouteError::RuntimeOnly),
        _ => Err(ModelRouteError::Unsupported),
    }
}

pub struct ModelEndpoint {
    pub target: ModelTarget,
    pub model: String,
    pub max_concurrent: usize,
    pub admission: BackendCallAdmission,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_output_tokens: Option<u64>,
    pub profile_visibility: Option<ModelProfileVisibility>,
}

/// Retains the exact selected profile and caller for native checks before
/// each plugin model request; it contains no credential material.
pub struct ModelProfileVisibility {
    pub access: ConfigAccess,
    pub owner: String,
    pub profile_id: String,
    pub profile_doc: String,
    pub profile_value: Value,
    pub backend_id: String,
    pub backend_doc: String,
    pub backend_value: Value,
}

impl std::fmt::Debug for ModelEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelEndpoint")
            .field("model", &self.model)
            .field("max_concurrent", &self.max_concurrent)
            .finish_non_exhaustive()
    }
}

pub trait ModelResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        binding: &'a ModelBinding,
        actor: Option<&'a identity::Did>,
    ) -> BoxFuture<'a, Result<ModelEndpoint>>;
}

pub struct AccessModels<A>(pub A);

impl<A> ModelResolver for AccessModels<A>
where
    A: std::borrow::Borrow<ConfigAccess> + Send + Sync,
{
    fn resolve<'a>(
        &'a self,
        binding: &'a ModelBinding,
        actor: Option<&'a identity::Did>,
    ) -> BoxFuture<'a, Result<ModelEndpoint>> {
        Box::pin(self.select(binding, actor, Purpose::Execute))
    }
}

enum Purpose {
    Preview,
    Execute,
}

impl<A> AccessModels<A>
where
    A: std::borrow::Borrow<ConfigAccess>,
{
    /// Pack clients may connect over GraphQL. Validate for the target runtime,
    /// but never hand a remote caller an executable native endpoint.
    pub async fn validate_binding(&self, binding: &ModelBinding) -> Result<()> {
        self.select(binding, None, Purpose::Preview).await.map(drop)
    }

    async fn select(
        &self,
        binding: &ModelBinding,
        actor: Option<&identity::Did>,
        purpose: Purpose,
    ) -> Result<ModelEndpoint> {
        let owner = binding.node_did.as_str();
        let profile_id = binding.profile_id.as_str();
        let access = self.0.borrow();
        if let (Some(configured), Some(actor)) = (access.actor_did(), actor) {
            anyhow::ensure!(
                configured == actor.as_str(),
                "plugin model caller does not match access"
            );
        }
        let profile_access = match (access.local_node(), actor) {
            (Some(node), Some(actor)) => ConfigAccess::local_as(Arc::clone(node), actor.clone()),
            (_, None) if access.actor_did().is_some() => access.clone(),
            (None, Some(_)) if access.actor_did().is_some() => access.clone(),
            _ => anyhow::bail!("plugin model requires an authenticated caller"),
        };
        let (profile_doc, profile_value, profile, backend_doc, backend_value, backend) =
            profile_access
                .transact_readonly("plugin.model_profile", |txn| {
                    Box::pin(async move {
                        let (profile_doc, profile_value) =
                            gents_documents::read_desired_state_record_in_txn(
                                txn,
                                Collection::InferenceProfile,
                                owner,
                                profile_id,
                            )
                            .await?
                            .with_context(|| "the selected inference profile is unavailable")?;
                        let profile: InferenceProfile =
                            gents_documents::decode_desired_state_document(&profile_value)?;
                        let (backend_doc, backend_value) =
                            gents_documents::read_desired_state_record_in_txn(
                                txn,
                                Collection::InferenceBackend,
                                owner,
                                &profile.backend_id,
                            )
                            .await?
                            .with_context(|| {
                                format!("the backend of profile {profile_id:?} no longer exists")
                            })?;
                        let backend: InferenceBackend =
                            serde_json::from_value(backend_value.clone())?;
                        Ok::<_, anyhow::Error>((
                            profile_doc,
                            profile_value,
                            profile,
                            backend_doc,
                            backend_value,
                            backend,
                        ))
                    })
                })
                .await?;
        let pools = profile_access.local_node().map_or_else(
            || Arc::new(BackendCallPools::default()),
            BackendCallPools::of,
        );
        let runtime = matches!(purpose, Purpose::Preview) || profile_access.local_node().is_some();
        let mut endpoint = endpoint_for_selected(&profile, &backend, runtime, &pools)?;
        endpoint.profile_visibility = Some(ModelProfileVisibility {
            access: profile_access,
            owner: owner.to_owned(),
            profile_id: profile_id.to_owned(),
            profile_doc,
            profile_value,
            backend_id: profile.backend_id.clone(),
            backend_doc,
            backend_value,
        });
        Ok(endpoint)
    }
}

pub fn endpoint_for(
    profile: &InferenceProfile,
    backend: &InferenceBackend,
) -> Result<ModelEndpoint> {
    endpoint_for_selected(profile, backend, false, &BackendCallPools::default())
}

fn endpoint_for_selected(
    profile: &InferenceProfile,
    backend: &InferenceBackend,
    allow_runtime_credential: bool,
    pools: &BackendCallPools,
) -> Result<ModelEndpoint> {
    backend.validate()?;
    profile.validate()?;
    anyhow::ensure!(
        backend.enabled,
        "the backend of profile {:?} is disabled",
        profile.profile_id
    );
    let kind = backend.provider_kind;
    let wire = OpenAiWireApi::effective_for_provider(kind, backend.openai_wire_api);
    let route = model_route(kind, wire, allow_runtime_credential).with_context(|| {
        format!(
            "cannot use profile {:?} as a plugin model",
            profile.profile_id
        )
    })?;
    let target = match route {
        Route::Chat => {
            let api_key = if matches!(
                backend.auth,
                gents_documents::BackendAuth::Credential { .. }
            ) {
                anyhow::ensure!(
                    allow_runtime_credential,
                    "runtime credential resolver required"
                );
                None
            } else {
                backend.auth.resolve_api_key()?
            };
            ModelTarget::ChatCompletions {
                url: format!(
                    "{}/chat/completions",
                    backend.endpoint.trim_end_matches('/')
                ),
                api_key,
            }
        }
        Route::Native => {
            gents_inference::resolved::validate_service_tier(kind, profile.service_tier)?;
            anyhow::ensure!(
                kind != BackendProviderKind::AnthropicApiKey
                    || !matches!(backend.auth, gents_documents::BackendAuth::Unauthenticated),
                "Anthropic requires an API key"
            );
            ModelTarget::Native
        }
    };
    let max_concurrent = usize::try_from(backend.effective_max_concurrent())
        .ok()
        .filter(|limit| *limit > 0)
        .with_context(|| {
            format!(
                "the backend of profile {:?} allows no requests",
                profile.profile_id
            )
        })?;
    let connect = backend
        .connect_timeout_secs
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS);
    let request = backend
        .request_timeout_secs
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS);
    Ok(ModelEndpoint {
        target,
        model: profile.model_name.clone(),
        max_concurrent,
        admission: pools.for_backend(
            &backend.node_did,
            &backend.backend_id,
            max_concurrent,
            usize::try_from(backend.effective_max_queue_depth()).unwrap_or_default(),
        ),
        connect_timeout: Duration::from_secs(connect.unsigned_abs()),
        request_timeout: Duration::from_secs(request.unsigned_abs()),
        max_output_tokens: profile
            .max_output_tokens
            .and_then(|tokens| u64::try_from(tokens).ok()),
        profile_visibility: None,
    })
}

#[cfg(test)]
#[path = "model_binding_tests.rs"]
mod tests;
