use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::backends::provider::BackendProviderKind;
use crate::backends::registry::backend_fields;
use crate::compaction::CompactionStrategy;
use gents_documents::inference_defaults::ReasoningEffort;
use gents_loop::completion_retry::CompletionRetryProfileFields;
use gents_loop::openai_wire::OpenAiWireApi;
use gents_store::identity::{NodeIdentity, RuntimeNode};

#[cfg(feature = "embedded-node")]
pub mod visibility;

pub const DEFAULT_CONTEXT_WINDOW: usize = 131_072;
pub const DEFAULT_MAX_OUTPUT_TOKENS: usize = 32_768;
pub const DEFAULT_MAX_TURNS: usize = 1_000;
pub const DEFAULT_STREAM_BATCH_MS: u64 = 1_000;
pub const DEFAULT_COMPACTION_THRESHOLD: f64 = 0.75;
pub use gents_loop::compaction::{
    DEFAULT_COMPACTION_SUMMARY_FILE_LIST_MAX, DEFAULT_COMPACTION_SUMMARY_MAX_OUTPUT_TOKENS,
    MAX_COMPACTION_SUMMARY_FILE_LIST_MAX, MAX_COMPACTION_SUMMARY_MAX_OUTPUT_TOKENS,
};
pub const DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS: u64 = 300;
/// Unset `title_timeout_secs` default: one title-generation attempt is bounded by this.
pub const DEFAULT_TITLE_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_MODEL_NAME: &str = "default";

/// A static builder has no persisted configuration documents. Managed agents
/// retain the physical documents of the resolved generation for native reads
/// at each provider-input assembly.
#[derive(Clone, Debug)]
pub enum ResolvedConfiguration {
    Static,
    #[cfg(feature = "embedded-node")]
    Documents(SelectedConfiguration),
}

#[derive(Clone, Debug)]
pub struct SelectedConfigurationDocument {
    pub version: String,
    pub collection: gents_store::collection::Collection,
    pub doc_id: String,
    pub logical_id: Option<String>,
}

#[cfg(feature = "embedded-node")]
#[derive(Clone)]
pub struct SelectedConfiguration {
    pub node: Arc<defra_node::Node>,
    pub actor: identity::Did,
    pub documents: Vec<SelectedConfigurationDocument>,
    pub summary_inference_doc_ids: Vec<String>,
}

#[cfg(feature = "embedded-node")]
impl std::fmt::Debug for SelectedConfiguration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedConfiguration")
            .field("actor", &self.actor)
            .field("documents", &self.documents)
            .field("summary_inference_doc_ids", &self.summary_inference_doc_ids)
            .finish_non_exhaustive()
    }
}

pub fn is_inference_collection(collection: gents_store::collection::Collection) -> bool {
    matches!(
        collection,
        gents_store::collection::Collection::InferenceProfile
            | gents_store::collection::Collection::InferenceBackend
            | gents_store::collection::Collection::InferenceSampling
            | gents_store::collection::Collection::InferenceExecution
            | gents_store::collection::Collection::InferenceRetryPolicy
    )
}

#[cfg(feature = "embedded-node")]
impl SelectedConfiguration {
    pub fn new(
        node: Arc<defra_node::Node>,
        actor: identity::Did,
        documents: Vec<SelectedConfigurationDocument>,
    ) -> Self {
        Self {
            node,
            actor,
            documents,
            summary_inference_doc_ids: Vec::new(),
        }
    }

    pub fn with_summary_inference_doc_ids(mut self, doc_ids: Vec<String>) -> Self {
        self.summary_inference_doc_ids = doc_ids;
        self
    }

    pub fn is_summary_inference_document(&self, document: &SelectedConfigurationDocument) -> bool {
        self.summary_inference_doc_ids
            .iter()
            .any(|id| id == &document.doc_id)
    }

    pub fn is_compaction_document(&self, document: &SelectedConfigurationDocument) -> bool {
        document.collection == gents_store::collection::Collection::Compaction
            || self.is_summary_inference_document(document)
    }

    pub fn is_main_inference_document(&self, document: &SelectedConfigurationDocument) -> bool {
        is_inference_collection(document.collection)
            && !self.is_summary_inference_document(document)
    }

    /// Replaces only the main inference documents with `replacement`'s main
    /// inference documents, preserving visibility checks on all retained
    /// non-inference documents (`Agent`, `AgentContext`, `Tools`, `Compaction`,
    /// `Skill`) and any separate summary-provider documents.
    pub fn replace_main_inference_from(&self, replacement: &Self) -> Self {
        let mut documents: Vec<SelectedConfigurationDocument> = self
            .documents
            .iter()
            .filter(|doc| !self.is_main_inference_document(doc))
            .cloned()
            .collect();
        documents.extend(
            replacement
                .documents
                .iter()
                .filter(|doc| replacement.is_main_inference_document(doc))
                .cloned(),
        );
        Self {
            node: Arc::clone(&self.node),
            actor: self.actor.clone(),
            documents,
            summary_inference_doc_ids: self.summary_inference_doc_ids.clone(),
        }
    }

    /// Replaces only the retained non-inference documents that tool rebinding
    /// actually rebuilds (`Agent`, `AgentContext`, `Tools`, `Skill`), keeping
    /// `self`'s main inference documents AND the pinned compactor's `Compaction`
    /// and summary-provider documents untouched.
    pub fn replace_rebound_tools_from(&self, replacement: &Self) -> Self {
        let mut documents: Vec<SelectedConfigurationDocument> = replacement
            .documents
            .iter()
            .filter(|doc| {
                !replacement.is_main_inference_document(doc)
                    && !replacement.is_compaction_document(doc)
            })
            .cloned()
            .collect();
        documents.extend(
            self.documents
                .iter()
                .filter(|doc| {
                    self.is_main_inference_document(doc) || self.is_compaction_document(doc)
                })
                .cloned(),
        );
        Self {
            node: Arc::clone(&self.node),
            actor: self.actor.clone(),
            documents,
            summary_inference_doc_ids: self.summary_inference_doc_ids.clone(),
        }
    }

    pub fn main_inference_doc_ids(&self) -> Vec<(gents_store::collection::Collection, String)> {
        self.documents
            .iter()
            .filter(|doc| self.is_main_inference_document(doc))
            .map(|doc| (doc.collection, doc.doc_id.clone()))
            .collect()
    }

    pub fn has_datastore_tool_surfaces(&self) -> bool {
        self.documents
            .iter()
            .any(|doc| doc.collection == gents_store::collection::Collection::DatastoreToolSurface)
    }

    pub fn same_retained_non_surface_roots(&self, other: &Self) -> bool {
        fn roots(
            config: &SelectedConfiguration,
        ) -> Vec<(gents_store::collection::Collection, &str)> {
            let mut ids: Vec<(gents_store::collection::Collection, &str)> = config
                .documents
                .iter()
                .filter(|doc| {
                    matches!(
                        doc.collection,
                        gents_store::collection::Collection::Agent
                            | gents_store::collection::Collection::AgentContext
                            | gents_store::collection::Collection::Tools
                            | gents_store::collection::Collection::Skill
                    )
                })
                .map(|doc| (doc.collection, doc.doc_id.as_str()))
                .collect();
            ids.sort_unstable();
            ids
        }
        roots(self) == roots(other)
    }
}

#[derive(Clone)]
pub struct ResolvedAgent {
    pub agent_did: String,
    pub display_name: Option<String>,
    pub node: Arc<RuntimeNode>,
    pub agent_identity: Arc<dyn NodeIdentity>,
    pub configuration: ResolvedConfiguration,
    pub backend_id: Option<String>,
    pub backend_provider_kind: BackendProviderKind,
    pub openai_wire_api: OpenAiWireApi,
    pub backend_endpoint: String,
    pub backend_auth: gents_documents::BackendAuth,
    pub claude_platform: Option<gents_documents::ClaudePlatform>,
    pub client_version: Option<String>,
    pub model_name: String,
    pub profile_id: Option<String>,
    pub service_tier: Option<ServiceTier>,
    pub replay_plaintext_reasoning: bool,
    /// Provider-advertised effort choices for the selected model. `None` is
    /// unknown and must not be inferred from the model name at dispatch.
    pub resolved_reasoning_efforts: Option<Vec<ReasoningEffort>>,
    pub context_window: usize,
    pub max_output_tokens: usize,
    pub max_turns: usize,
    pub max_turns_provenance: MaxTurnsProvenance,
    pub system_prompt: String,
    pub message_time_mode: gents_protocol::message_time::MessageTimeMode,
    pub compaction: Option<gents_documents::CompactionConfig>,
    pub compaction_inference: Option<ResolvedInference>,
    pub max_total_tokens: Option<u64>,
    pub max_invalid_tool_calls: usize,
    pub repeated_tool_failure_limit: usize,
    /// The successor budget this Agent's requests pin at their first claim.
    pub max_request_retries: u64,
    /// The Agent's own count of requests it works on at once per level.
    pub request_workers: Option<usize>,
    /// The most of those requests that may wait with their worker given back.
    pub wait_cap: Option<usize>,
    pub stream_batch_ms: u64,
    pub stream_liveness_timeout: Duration,
    pub provider_idle_timeout: Duration,
    pub title_timeout: Duration,
    pub deadline_duration: Duration,
    pub completion_retry: CompletionRetryProfileFields,
    pub sampling: SamplingConfig,
    /// Effective skill set for this agent. Their tool deps are intersected with
    pub skills: Vec<gents_documents::skills::Skill>,
    /// Credential ids of the backend's account pool in rotation order; empty
    /// unless the backend rotates a pool. Part of the slot fingerprint, so an
    /// account signing in, out or being disabled rebuilds the live client.
    pub oauth_pool: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedInference {
    pub backend: gents_documents::InferenceBackend,
    pub profile: gents_documents::InferenceProfile,
    pub sampling: Option<gents_documents::InferenceSampling>,
    pub execution: Option<gents_documents::InferenceExecution>,
    pub retry_policy: Option<gents_documents::InferenceRetryPolicy>,
    pub advertised_model: Option<gents_documents::AdvertisedModel>,
}

impl ResolvedInference {
    pub fn resolved_reasoning_efforts(&self) -> Option<Vec<ReasoningEffort>> {
        let advertised = self
            .advertised_model
            .as_ref()
            .and_then(|model| model.reasoning_efforts.as_deref());
        if self.backend.provider_kind.uses_messages_wire() {
            crate::backends::setup::claude_supported_reasoning_efforts(
                &self.profile.model_name,
                advertised,
            )
        } else {
            advertised.map(|values| values.to_vec())
        }
    }

    pub fn context_window(&self) -> Result<usize> {
        positive_inference_limit(
            self.profile.context_window.or_else(|| {
                self.advertised_model
                    .as_ref()
                    .and_then(|model| model.context_window)
            }),
            DEFAULT_CONTEXT_WINDOW,
            "context_window",
        )
    }

    pub fn max_output_tokens(&self) -> Result<usize> {
        positive_inference_limit(
            self.profile.max_output_tokens.or_else(|| {
                self.advertised_model
                    .as_ref()
                    .and_then(|model| model.max_output_tokens)
            }),
            DEFAULT_MAX_OUTPUT_TOKENS,
            "max_output_tokens",
        )
    }

    pub fn max_turns(&self) -> Result<ResolvedMaxTurns> {
        resolve_max_turns(
            self.execution
                .as_ref()
                .and_then(|execution| execution.max_turns),
        )
    }

    pub fn max_invalid_tool_calls(&self) -> Result<usize> {
        self.execution
            .clone()
            .unwrap_or_default()
            .invalid_tool_call_allowance()
            .context("max_invalid_tool_calls must be positive")
    }

    pub fn repeated_tool_failure_limit(&self) -> Result<usize> {
        self.execution
            .clone()
            .unwrap_or_default()
            .repeated_failure_limit()
            .context("repeated_tool_failure_limit must be positive")
    }

    pub fn max_request_retries(&self) -> Result<u64> {
        Ok(self
            .execution
            .clone()
            .unwrap_or_default()
            .request_retry_budget()?)
    }

    pub fn sampling_config(&self) -> Result<SamplingConfig> {
        validate_service_tier(self.backend.provider_kind, self.profile.service_tier)?;
        let sampling = self.sampling.clone().unwrap_or_default();
        let result = SamplingConfig {
            temperature: sampling.temperature,
            top_p: sampling.top_p,
            top_k: sampling.top_k,
            seed: sampling.seed,
            min_p: sampling.min_p,
            frequency_penalty: sampling.frequency_penalty,
            presence_penalty: sampling.presence_penalty,
            repetition_penalty: sampling.repetition_penalty,
            reasoning_effort: self.profile.reasoning_effort,
            max_tokens: Some(u64::try_from(self.max_output_tokens()?)?),
        };
        let backend = backend_fields(&self.backend);
        result.validate_for_provider(backend.backend_provider_kind, backend.openai_wire_api)?;
        Ok(result)
    }
}

fn positive_inference_limit(value: Option<i64>, default: usize, field: &str) -> Result<usize> {
    match value {
        None => Ok(default),
        Some(value) if value > 0 => Ok(usize::try_from(value)?),
        Some(_) => anyhow::bail!("{field} must be positive"),
    }
}

pub use gents_loop::provider_input::ServiceTier;

pub fn supports_service_tier(provider: BackendProviderKind) -> bool {
    matches!(
        provider,
        BackendProviderKind::OpenAiCompatible | BackendProviderKind::ChatGptCodex
    )
}

pub fn validate_service_tier(
    provider: BackendProviderKind,
    tier: Option<ServiceTier>,
) -> Result<()> {
    anyhow::ensure!(
        tier.is_none() || supports_service_tier(provider),
        "{provider} does not support selecting a service tier"
    );
    Ok(())
}

/// Chat Completions on an OpenAI-compatible server and OpenRouter take a
/// sampling `seed`; Responses, Messages and the subscription transports do not.
pub fn supports_sampling_seed(provider: BackendProviderKind, wire: OpenAiWireApi) -> bool {
    matches!(
        (provider, wire),
        (
            BackendProviderKind::OpenAiCompatible | BackendProviderKind::Vllm,
            OpenAiWireApi::ChatCompletions
        ) | (BackendProviderKind::OpenRouter, _)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxTurnsProvenance {
    /// A request's own `max_turns`, admitted because it narrowed the ceiling.
    Request,
    Default,
    ExecutionProfile,
    BuilderOverride,
}

impl MaxTurnsProvenance {
    pub fn describe(self) -> &'static str {
        match self {
            MaxTurnsProvenance::Request => {
                "max_turns was requested by this request and narrows what the agent configures; a request can lower this ceiling but never raise it"
            }
            MaxTurnsProvenance::Default => {
                "no max_turns is configured for this agent; this is the built-in default — raise it by setting max_turns on the InferenceExecution document bound to the agent's inference profile (see config [\"help\",\"execution\"])"
            }
            MaxTurnsProvenance::ExecutionProfile => {
                "max_turns is set explicitly by the InferenceExecution document bound to this agent's inference profile (see config [\"help\",\"execution\"])"
            }
            MaxTurnsProvenance::BuilderOverride => {
                "max_turns was overridden programmatically by the host; no InferenceExecution document controls it"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedMaxTurns {
    pub value: usize,
    pub provenance: MaxTurnsProvenance,
}

fn resolve_max_turns(configured: Option<i64>) -> Result<ResolvedMaxTurns> {
    let provenance = if configured.is_some() {
        MaxTurnsProvenance::ExecutionProfile
    } else {
        MaxTurnsProvenance::Default
    };
    let value = positive_inference_limit(configured, DEFAULT_MAX_TURNS, "max_turns")?;
    Ok(ResolvedMaxTurns { value, provenance })
}

/// The turn budget one request runs under and where it came from, decided once
/// so enforcement and the report of who set it cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnBudget {
    pub turns: usize,
    pub provenance: MaxTurnsProvenance,
}

/// Lean `CompletionBudget.resolve`: a claim's pin, when one was written, is the
/// budget its redrive enforces, so a ceiling that rose after the claim cannot
/// widen what the run already ran under; only an unpinned request resolves its
/// `max_turns`. Resolving one: absence inherits the agent's ceiling, a lower
/// request narrows it, a higher request is clamped because the ceiling is a
/// ceiling rather than a default, and zero admits no dispatch at all, so a
/// request asking for it is refused instead of run to an empty result.
pub fn request_turn_budget(
    requested: Option<u32>,
    pinned: Option<i64>,
    ceiling: ResolvedMaxTurns,
) -> Result<TurnBudget> {
    let requested = requested
        .map(|turns| usize::try_from(turns).context("requested max_turns is out of range"))
        .transpose()?;
    if let Some(pinned) = pinned {
        let pinned = usize::try_from(pinned).context("pinned max_turns is out of range")?;
        anyhow::ensure!(
            pinned > 0,
            "pinned max_turns must be positive: a budget of no turn admits no dispatch"
        );
        return Ok(TurnBudget {
            turns: pinned,
            provenance: if requested == Some(pinned) {
                MaxTurnsProvenance::Request
            } else {
                ceiling.provenance
            },
        });
    }
    let Some(requested) = requested else {
        return Ok(TurnBudget {
            turns: ceiling.value,
            provenance: ceiling.provenance,
        });
    };
    if requested == 0 {
        anyhow::bail!(
            "requested max_turns must be positive: a budget of no turn admits no dispatch"
        );
    }
    Ok(if requested <= ceiling.value {
        TurnBudget {
            turns: requested,
            provenance: MaxTurnsProvenance::Request,
        }
    } else {
        TurnBudget {
            turns: ceiling.value,
            provenance: ceiling.provenance,
        }
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SamplingConfig {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<i64>,
    pub seed: Option<i64>,
    /// Sampling knobs the provider takes as extra body params:
    /// `CompletionRequest` models only `temperature`, so everything else rides
    /// `additional_params` — see [`SamplingConfig::additional_params`].
    pub min_p: Option<f64>,
    pub frequency_penalty: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub repetition_penalty: Option<f64>,
    pub max_tokens: Option<u64>,
    pub reasoning_effort: Option<ReasoningEffort>,
}

impl SamplingConfig {
    pub fn validate_for_provider(
        self,
        provider_kind: BackendProviderKind,
        openai_wire_api: OpenAiWireApi,
    ) -> Result<()> {
        let Some(seed) = self.seed else {
            return Ok(());
        };
        if seed < 0 {
            anyhow::bail!("sampling seed must be non-negative");
        }
        if !supports_sampling_seed(provider_kind, openai_wire_api) {
            anyhow::bail!(
                "sampling seed is unsupported by provider {} on the {} wire",
                provider_kind,
                openai_wire_api
            );
        }
        Ok(())
    }

    pub fn is_empty(self) -> bool {
        self.temperature.is_none()
            && self.top_p.is_none()
            && self.top_k.is_none()
            && self.seed.is_none()
            && self.min_p.is_none()
            && self.frequency_penalty.is_none()
            && self.presence_penalty.is_none()
            && self.repetition_penalty.is_none()
            && self.max_tokens.is_none()
            && self.reasoning_effort.is_none()
    }

    pub fn additional_params(self) -> Option<serde_json::Value> {
        let mut params = serde_json::Map::new();
        if let Some(top_p) = self.top_p {
            params.insert("top_p".to_string(), serde_json::json!(top_p));
        }
        if let Some(top_k) = self.top_k {
            params.insert("top_k".to_string(), serde_json::json!(top_k));
        }
        if let Some(seed) = self.seed {
            params.insert("seed".to_string(), serde_json::json!(seed));
        }
        if let Some(min_p) = self.min_p {
            params.insert("min_p".to_string(), serde_json::json!(min_p));
        }
        if let Some(frequency_penalty) = self.frequency_penalty {
            params.insert(
                "frequency_penalty".to_string(),
                serde_json::json!(frequency_penalty),
            );
        }
        if let Some(presence_penalty) = self.presence_penalty {
            params.insert(
                "presence_penalty".to_string(),
                serde_json::json!(presence_penalty),
            );
        }
        if let Some(repetition_penalty) = self.repetition_penalty {
            params.insert(
                "repetition_penalty".to_string(),
                serde_json::json!(repetition_penalty),
            );
        }

        (!params.is_empty()).then_some(serde_json::Value::Object(params))
    }
}

impl std::fmt::Debug for ResolvedAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedAgent")
            .field("agent_did", &self.agent_did)
            .field("display_name", &self.display_name)
            .field("configuration", &self.configuration)
            .field("node_did", &self.node.node_did)
            .field("backend_id", &self.backend_id)
            .field("backend_provider_kind", &self.backend_provider_kind)
            .field("openai_wire_api", &self.openai_wire_api)
            .field("backend_endpoint", &self.backend_endpoint)
            .field("backend_auth", &self.backend_auth)
            .field("claude_platform", &self.claude_platform)
            .field("model_name", &self.model_name)
            .field("service_tier", &self.service_tier)
            .field(
                "replay_plaintext_reasoning",
                &self.replay_plaintext_reasoning,
            )
            .field(
                "resolved_reasoning_efforts",
                &self.resolved_reasoning_efforts,
            )
            .field("context_window", &self.context_window)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("max_turns", &self.max_turns)
            .field("max_turns_provenance", &self.max_turns_provenance)
            .field("system_prompt", &self.system_prompt)
            .field("compaction", &self.compaction)
            .field("compaction_inference", &self.compaction_inference)
            .field("max_total_tokens", &self.max_total_tokens)
            .field("max_invalid_tool_calls", &self.max_invalid_tool_calls)
            .field(
                "repeated_tool_failure_limit",
                &self.repeated_tool_failure_limit,
            )
            .field("max_request_retries", &self.max_request_retries)
            .field("request_workers", &self.request_workers)
            .field("wait_cap", &self.wait_cap)
            .field("stream_batch_ms", &self.stream_batch_ms)
            .field("stream_liveness_timeout", &self.stream_liveness_timeout)
            .field("provider_idle_timeout", &self.provider_idle_timeout)
            .field("title_timeout", &self.title_timeout)
            .field("deadline_duration", &self.deadline_duration)
            .field("completion_retry", &self.completion_retry)
            .field("sampling", &self.sampling)
            .field("skills", &self.skills)
            .field("oauth_pool", &self.oauth_pool)
            .finish()
    }
}

impl ResolvedAgent {
    pub fn effective_inference(
        &self,
    ) -> gents_protocol::node_readiness::EffectiveInferenceSettings {
        let configured = self.sampling.reasoning_effort;
        let sent = crate::backends::setup::sent_reasoning_effort(
            self.backend_provider_kind,
            self.openai_wire_api,
            &self.backend_endpoint,
            self.resolved_reasoning_efforts.as_deref(),
            configured,
        );
        let reasoning_effort_dispatch = match (configured, sent) {
            (None, _) => gents_protocol::node_readiness::ReasoningEffortBinding::Unset,
            (Some(_), Some(sent)) => gents_protocol::node_readiness::ReasoningEffortBinding::Sent {
                effort: sent.as_str().to_string(),
            },
            (Some(configured), None) => {
                gents_protocol::node_readiness::ReasoningEffortBinding::DroppedUnsupported {
                    effort: configured.as_str().to_string(),
                    advertised: self.resolved_reasoning_efforts.as_ref().map(|efforts| {
                        efforts
                            .iter()
                            .map(|effort| effort.as_str().to_string())
                            .collect()
                    }),
                }
            }
        };
        let service_tier = match self.service_tier {
            Some(tier) => gents_protocol::node_readiness::ServiceTierBinding::Selected {
                tier: tier.as_str().to_string(),
            },
            None if supports_service_tier(self.backend_provider_kind) => {
                gents_protocol::node_readiness::ServiceTierBinding::Unset
            }
            None => gents_protocol::node_readiness::ServiceTierBinding::NotSupportedByProvider,
        };
        gents_protocol::node_readiness::EffectiveInferenceSettings {
            profile_id: self.profile_id.clone(),
            backend_id: self.backend_id.clone(),
            model_name: self.model_name.clone(),
            reasoning_effort: configured.map(|effort| effort.as_str().to_string()),
            service_tier,
            reasoning_effort_dispatch,
        }
    }

    pub fn executed_inference(
        &self,
        runtime_generation: u64,
    ) -> gents_protocol::row::ExecutedInferenceSettings {
        gents_protocol::row::ExecutedInferenceSettings {
            model_name: self.model_name.clone(),
            reasoning_effort: self
                .sampling
                .reasoning_effort
                .map(|effort| effort.as_str().to_string()),
            service_tier: self.service_tier.map(|tier| tier.as_str().to_string()),
            inference_profile_id: self.profile_id.clone(),
            runtime_generation: Some(runtime_generation),
        }
    }

    pub fn compaction_threshold(&self) -> f64 {
        self.compaction
            .as_ref()
            .and_then(|config| config.threshold)
            .unwrap_or(DEFAULT_COMPACTION_THRESHOLD)
    }

    pub fn compaction_strategy(&self) -> CompactionStrategy {
        self.compaction
            .as_ref()
            .map(|config| config.strategy.clone())
            .unwrap_or(CompactionStrategy::StripThenSummarize)
    }

    pub fn compaction_prune_mode(&self) -> gents_loop::compaction::PruningMode {
        self.compaction
            .as_ref()
            .map(|config| config.prune_mode)
            .unwrap_or_default()
    }

    pub fn compaction_prune_cache_ttl_seconds(&self) -> Option<u64> {
        self.compaction
            .as_ref()
            .and_then(|config| config.prune_cache_ttl_seconds)
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0)
    }

    pub fn node_did(&self) -> &str {
        &self.node.node_did
    }

    pub fn node_identity(&self) -> &Arc<dyn NodeIdentity> {
        &self.node.identity
    }

    pub fn agent_did(&self) -> &str {
        self.agent_identity.did()
    }

    pub fn agent_identity(&self) -> &Arc<dyn NodeIdentity> {
        &self.agent_identity
    }

    pub fn resolve_backend_api_key(&self) -> Result<Option<String>> {
        self.backend_auth.resolve_api_key().map_err(|error| {
            anyhow::anyhow!(
                "backend {} for agent {}: {error:#}",
                self.backend_id.as_deref().unwrap_or("<unbound>"),
                self.agent_did
            )
        })
    }

    pub fn completion_client_api_key(&self) -> Result<String> {
        Ok(self
            .resolve_backend_api_key()?
            .unwrap_or_else(|| "no-key".to_string()))
    }
}

pub fn resolve_backend_api_key(
    backend: &gents_documents::InferenceBackend,
) -> Result<Option<String>> {
    backend
        .auth
        .resolve_api_key()
        .map_err(|error| anyhow::anyhow!("backend {}: {error:#}", backend.backend_id))
}

pub fn validate_advertised_context_override(
    profile: &gents_documents::InferenceProfile,
    model: &gents_documents::AdvertisedModel,
) -> anyhow::Result<()> {
    let Some(selected) = profile.context_window else {
        return Ok(());
    };
    let Some(maximum) = model.max_context_window.filter(|maximum| {
        *maximum > 0
            && model
                .context_window
                .is_none_or(|default| default > 0 && default <= *maximum)
    }) else {
        return Ok(());
    };
    anyhow::ensure!(
        selected <= maximum,
        "profile {} context window {} exceeds model {} advertised maximum {}",
        profile.profile_id,
        selected,
        profile.model_name,
        maximum
    );
    Ok(())
}

pub fn backend_catalog<'a>(
    backend: &gents_documents::InferenceBackend,
    observation: Option<&'a gents_documents::InferenceBackendObservation>,
) -> anyhow::Result<Option<&'a gents_documents::BackendModelCatalog>> {
    let credential_scope = backend
        .auth
        .uses_node_oauth()
        .then_some(backend.node_did.as_str());
    Ok(observation
        .filter(|observation| observation.backend_id == backend.backend_id)
        .map(|observation| observation.catalog_for(credential_scope))
        .transpose()?
        .flatten())
}

pub fn admits_reasoning_effort(
    backend: &gents_documents::InferenceBackend,
    effort: ReasoningEffort,
    advertised: &[ReasoningEffort],
) -> bool {
    advertised.contains(&effort) || backend.provider_kind == BackendProviderKind::OpenAiCompatible
}

fn format_effort_choices(choices: &[&str]) -> String {
    match choices {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} or {second}"),
        [head @ .., last] => format!("{} or {last}", head.join(", ")),
    }
}

pub fn format_reasoning_effort_rejection(
    profile: Option<&str>,
    effort: Option<ReasoningEffort>,
    model: &str,
    accepted: &[&str],
) -> String {
    let prefix = match profile {
        Some(profile) => format!("profile {profile}: "),
        None => String::new(),
    };
    let base = match effort {
        Some(effort) => {
            format!(
                "{prefix}reasoning_effort '{}' isn't accepted by {model}",
                effort.as_str()
            )
        }
        None => format!("{prefix}reasoning_effort isn't accepted by {model}"),
    };
    if accepted.is_empty() {
        base
    } else {
        format!("{base}; it accepts {}", format_effort_choices(accepted))
    }
}

fn format_unsupported_reasoning_effort(
    profile_id: &str,
    effort: ReasoningEffort,
    model_name: &str,
    supported: &[ReasoningEffort],
) -> String {
    if supported.is_empty() {
        format!(
            "{}; it advertises no reasoning effort values",
            format_reasoning_effort_rejection(Some(profile_id), Some(effort), model_name, &[])
        )
    } else {
        let accepted: Vec<&str> = supported
            .iter()
            .copied()
            .map(ReasoningEffort::as_str)
            .collect();
        format_reasoning_effort_rejection(Some(profile_id), Some(effort), model_name, &accepted)
    }
}

pub fn profile_reasoning_effort_warning(
    backend: &gents_documents::InferenceBackend,
    profile: &gents_documents::InferenceProfile,
    observation: Option<&gents_documents::InferenceBackendObservation>,
) -> Option<String> {
    if let Some(unsent) = unsent_reasoning_effort(backend, profile, observation) {
        return Some(unsent.to_string());
    }
    let effort = profile.reasoning_effort?;
    let model = backend_catalog(backend, observation)
        .ok()
        .flatten()
        .and_then(|catalog| {
            catalog
                .models
                .iter()
                .find(|model| model.model_name == profile.model_name)
        })?;
    let supported = model.reasoning_efforts.as_deref()?;
    if supported.contains(&effort) {
        return None;
    }
    Some(format_unsupported_reasoning_effort(
        &profile.profile_id,
        effort,
        &profile.model_name,
        supported,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsentReasoningEffortReason {
    NoCatalog,
    CatalogPredatesEffortDiscovery,
    AdvertisesNone,
    Advertises(Vec<ReasoningEffort>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsentReasoningEffort {
    pub profile_id: String,
    pub model_name: String,
    pub effort: ReasoningEffort,
    pub reason: UnsentReasoningEffortReason,
}

impl UnsentReasoningEffort {
    pub fn advertised(&self) -> Option<&[ReasoningEffort]> {
        match &self.reason {
            UnsentReasoningEffortReason::NoCatalog
            | UnsentReasoningEffortReason::CatalogPredatesEffortDiscovery => None,
            UnsentReasoningEffortReason::AdvertisesNone => Some(&[]),
            UnsentReasoningEffortReason::Advertises(list) => Some(list),
        }
    }
}

impl std::fmt::Display for UnsentReasoningEffort {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match &self.reason {
            UnsentReasoningEffortReason::NoCatalog => {
                "has no discovered catalog; run `gents config backend discover-models`".to_string()
            }
            UnsentReasoningEffortReason::CatalogPredatesEffortDiscovery => {
                "catalog predates effort discovery; run `gents config backend discover-models`"
                    .to_string()
            }
            UnsentReasoningEffortReason::AdvertisesNone => {
                "advertises no reasoning effort".to_string()
            }
            UnsentReasoningEffortReason::Advertises(list) => format!(
                "advertises {}",
                list.iter()
                    .map(|effort| effort.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        write!(
            formatter,
            "profile {} reasoning effort {} is not sent: model {} {reason}; the model default applies",
            self.profile_id,
            self.effort.as_str(),
            self.model_name
        )
    }
}

pub fn unsent_reasoning_effort(
    backend: &gents_documents::InferenceBackend,
    profile: &gents_documents::InferenceProfile,
    observation: Option<&gents_documents::InferenceBackendObservation>,
) -> Option<UnsentReasoningEffort> {
    let effort = profile.reasoning_effort?;
    let fields = backend_fields(backend);
    let model = backend_catalog(backend, observation)
        .ok()
        .flatten()
        .and_then(|catalog| {
            catalog
                .models
                .iter()
                .find(|model| model.model_name == profile.model_name)
        });
    let advertised = model.and_then(|model| model.reasoning_efforts.as_deref());
    crate::backends::setup::sent_reasoning_effort(
        fields.backend_provider_kind,
        fields.openai_wire_api,
        &fields.backend_endpoint,
        advertised,
        Some(effort),
    )
    .is_none()
    .then(|| UnsentReasoningEffort {
        profile_id: profile.profile_id.clone(),
        model_name: profile.model_name.clone(),
        effort,
        reason: unsent_reasoning_effort_reason(model.is_some(), advertised),
    })
}

pub fn unsent_reasoning_effort_reason(
    model_discovered: bool,
    advertised: Option<&[ReasoningEffort]>,
) -> UnsentReasoningEffortReason {
    match (model_discovered, advertised) {
        (false, _) => UnsentReasoningEffortReason::NoCatalog,
        (true, None) => UnsentReasoningEffortReason::CatalogPredatesEffortDiscovery,
        (true, Some([])) => UnsentReasoningEffortReason::AdvertisesNone,
        (true, Some(list)) => UnsentReasoningEffortReason::Advertises(list.to_vec()),
    }
}

pub fn advertised_model_for_profile(
    backend: &gents_documents::InferenceBackend,
    profile: &gents_documents::InferenceProfile,
    observation: Option<&gents_documents::InferenceBackendObservation>,
) -> anyhow::Result<Option<gents_documents::AdvertisedModel>> {
    validate_service_tier(backend.provider_kind, profile.service_tier)?;
    anyhow::ensure!(
        profile.replay_plaintext_reasoning != Some(true)
            || gents_loop::provider_input::supports_plaintext_reasoning_replay(
                backend.provider_kind,
                OpenAiWireApi::effective_for_provider(
                    backend.provider_kind,
                    backend.openai_wire_api,
                ),
            ),
        "replay_plaintext_reasoning requires a vLLM or OpenAI-compatible Chat Completions backend"
    );
    let Some(catalog) = backend_catalog(backend, observation)? else {
        return Ok(None);
    };
    if catalog.models.is_empty() {
        return Ok(None);
    }
    let mut models = catalog
        .models
        .iter()
        .filter(|model| model.model_name == profile.model_name);
    let Some(model) = models.next() else {
        if catalog.models.iter().any(|model| model.model_name == "*") {
            return Ok(None);
        }
        anyhow::bail!(
            "model {} is not advertised by backend {} in the selected credential scope",
            profile.model_name,
            backend.backend_id
        );
    };
    anyhow::ensure!(
        models.next().is_none(),
        "ambiguous advertised model {}",
        profile.model_name
    );
    if let (Some(effort), Some(supported)) =
        (profile.reasoning_effort, model.reasoning_efforts.as_ref())
    {
        if !admits_reasoning_effort(backend, effort, supported) {
            anyhow::bail!(
                "{}",
                format_unsupported_reasoning_effort(
                    &profile.profile_id,
                    effort,
                    &profile.model_name,
                    supported,
                )
            );
        }
    }
    validate_advertised_context_override(profile, model)?;
    Ok(Some(model.clone()))
}

/// The provider rules for admitting an InferenceProfile on its backend,
/// handed to configuration publication.
pub struct ProviderProfilePolicy;

#[async_trait::async_trait]
impl gents_documents::inference_backend::AdvertisedProfilePolicy for ProviderProfilePolicy {
    async fn validate_advertised_profile(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        owner: &str,
        backend: &gents_documents::InferenceBackend,
        profile: &gents_documents::InferenceProfile,
    ) -> anyhow::Result<()> {
        let observation = crate::backends::registry::lookup_backend_observation_in_txn(
            txn,
            owner,
            &backend.backend_id,
        )
        .await?;
        advertised_model_for_profile(backend, profile, observation.as_ref())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_documents::inference_defaults::{
        DEFAULT_DEADLINE_DURATION_SECS, DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS,
    };
    use gents_store::identity::KeyIdentity;

    /// The family names provenances the way the owner does, which stays stable
    /// while the Rust enum keeps its longer names, so the replay maps both ways
    /// instead of renaming either to fit the other.
    #[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum ModelProvenance {
        Request,
        Execution,
        Builder,
        Default,
    }

    impl From<MaxTurnsProvenance> for ModelProvenance {
        fn from(provenance: MaxTurnsProvenance) -> Self {
            match provenance {
                MaxTurnsProvenance::Request => ModelProvenance::Request,
                MaxTurnsProvenance::ExecutionProfile => ModelProvenance::Execution,
                MaxTurnsProvenance::BuilderOverride => ModelProvenance::Builder,
                MaxTurnsProvenance::Default => ModelProvenance::Default,
            }
        }
    }

    impl From<ModelProvenance> for MaxTurnsProvenance {
        fn from(provenance: ModelProvenance) -> Self {
            match provenance {
                ModelProvenance::Request => MaxTurnsProvenance::Request,
                ModelProvenance::Execution => MaxTurnsProvenance::ExecutionProfile,
                ModelProvenance::Builder => MaxTurnsProvenance::BuilderOverride,
                ModelProvenance::Default => MaxTurnsProvenance::Default,
            }
        }
    }

    /// The one place the owner's budget rule meets the resolved agent: every
    /// case it emits, run through the entry point enforcement reads.
    #[test]
    fn generated_request_turn_budget_matches_the_lean_owner() {
        use gents_lean_vocab::families::completion_budget_turn_budget as family;

        family::replay::<ModelProvenance>(|input| {
            let ceiling = ResolvedMaxTurns {
                value: usize::try_from(input.ceiling).expect("modeled ceiling fits usize"),
                provenance: input.ceiling_provenance.into(),
            };
            let requested = input
                .requested
                .map(|turns| u32::try_from(turns).expect("modeled request fits u32"));
            let pinned = input
                .pinned
                .map(|turns| i64::try_from(turns).expect("modeled pin fits i64"));
            match request_turn_budget(requested, pinned, ceiling) {
                Ok(budget) => family::Observation {
                    budget: u64::try_from(budget.turns).expect("enforced budget fits u64"),
                    provenance: budget.provenance.into(),
                    refused: false,
                },
                Err(_) => family::Observation {
                    budget: 0,
                    provenance: MaxTurnsProvenance::Request.into(),
                    refused: true,
                },
            }
        });
    }

    fn stub_node() -> Arc<RuntimeNode> {
        let identity = Arc::new(
            KeyIdentity::load_or_create(
                std::env::temp_dir().join(format!("config-agent-{}.key", uuid::Uuid::new_v4())),
                None,
            )
            .unwrap(),
        );
        Arc::new(RuntimeNode {
            node_did: identity.did().to_string(),
            identity,
            default_agent_did: String::new(),
            display_name: None,
            enabled: true,
        })
    }

    #[test]
    fn dropped_effort_reasons_distinguish_unknown_from_absent_support() {
        assert_eq!(
            unsent_reasoning_effort_reason(false, None),
            UnsentReasoningEffortReason::NoCatalog
        );
        assert_eq!(
            unsent_reasoning_effort_reason(false, Some(&[ReasoningEffort::Low])),
            UnsentReasoningEffortReason::NoCatalog
        );
        assert_eq!(
            unsent_reasoning_effort_reason(true, None),
            UnsentReasoningEffortReason::CatalogPredatesEffortDiscovery
        );
        assert_eq!(
            unsent_reasoning_effort_reason(true, Some(&[])),
            UnsentReasoningEffortReason::AdvertisesNone
        );
        assert_eq!(
            unsent_reasoning_effort_reason(true, Some(&[ReasoningEffort::Low])),
            UnsentReasoningEffortReason::Advertises(vec![ReasoningEffort::Low])
        );
    }

    #[test]
    fn the_owner_returns_a_structured_dropped_effort_reason() {
        let backend: gents_documents::InferenceBackend =
            serde_json::from_value(serde_json::json!({
                "node_did": "did:test:node",
                "backend_id": "xai",
                "name": "xai",
                "provider_kind": "OpenAiCompatible",
                "openai_wire_api": "responses",
                "endpoint": crate::backends::setup::XAI_API_ENDPOINT,
                "auth": {"kind": "unauthenticated"},
            }))
            .expect("canonical backend fixture");
        let profile = gents_documents::InferenceProfile {
            node_did: "did:test:node".to_string(),
            profile_id: "grok".to_string(),
            backend_id: "xai".to_string(),
            model_name: "grok-4".to_string(),
            reasoning_effort: Some(ReasoningEffort::Medium),
            ..Default::default()
        };
        let unsent =
            unsent_reasoning_effort(&backend, &profile, None).expect("the effort is not sent");
        assert_eq!(unsent.effort, ReasoningEffort::Medium);
        assert_eq!(unsent.profile_id, "grok");
        assert_eq!(unsent.model_name, "grok-4");
        assert_eq!(unsent.reason, UnsentReasoningEffortReason::NoCatalog);
        assert_eq!(unsent.advertised(), None);

        let sent = gents_documents::InferenceProfile {
            reasoning_effort: None,
            ..profile
        };
        assert!(unsent_reasoning_effort(&backend, &sent, None).is_none());
    }

    #[test]
    fn a_dropped_effort_keeps_its_operator_text() {
        let unsent = UnsentReasoningEffort {
            profile_id: "grok".to_string(),
            model_name: "grok-4".to_string(),
            effort: ReasoningEffort::Medium,
            reason: UnsentReasoningEffortReason::Advertises(vec![
                ReasoningEffort::Low,
                ReasoningEffort::High,
            ]),
        };
        assert_eq!(
            unsent.to_string(),
            "profile grok reasoning effort medium is not sent: model grok-4 advertises low, high; the model default applies"
        );
        assert_eq!(
            unsent.advertised(),
            Some([ReasoningEffort::Low, ReasoningEffort::High].as_slice())
        );
    }

    #[test]
    fn effective_inference_reports_the_sent_effort_and_selected_tier() {
        let mut agent_config = agent_with_wire(OpenAiWireApi::ChatCompletions);
        agent_config.model_name = "model-a".to_string();
        agent_config.model_name = "model-a".to_owned();
        agent_config.sampling.reasoning_effort = Some(ReasoningEffort::Low);
        agent_config.service_tier = Some(ServiceTier::Fast);
        let effective = agent_config.effective_inference();
        assert_eq!(effective.model_name, "model-a");
        assert_eq!(effective.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(
            effective.service_tier,
            gents_protocol::node_readiness::ServiceTierBinding::Selected {
                tier: "fast".to_string()
            }
        );
        assert_eq!(
            effective.reasoning_effort_dispatch,
            gents_protocol::node_readiness::ReasoningEffortBinding::Sent {
                effort: "low".to_string()
            }
        );
    }

    #[test]
    fn an_unset_selection_is_reported_as_unset_not_as_a_default() {
        let agent_config = agent_with_wire(OpenAiWireApi::ChatCompletions);
        let effective = agent_config.effective_inference();
        assert_eq!(effective.reasoning_effort, None);
        assert_eq!(
            effective.service_tier,
            gents_protocol::node_readiness::ServiceTierBinding::Unset
        );
        assert_eq!(
            effective.reasoning_effort_dispatch,
            gents_protocol::node_readiness::ReasoningEffortBinding::Unset
        );
    }

    #[test]
    fn a_dropped_effort_is_reported_as_dropped_with_the_advertised_list() {
        let mut agent_config = agent_with_wire(OpenAiWireApi::Responses);
        agent_config.backend_endpoint = crate::backends::setup::XAI_API_ENDPOINT.to_string();
        agent_config.sampling.reasoning_effort = Some(ReasoningEffort::Medium);
        agent_config.resolved_reasoning_efforts = Some(vec![ReasoningEffort::Low]);
        let effective = agent_config.effective_inference();
        assert_eq!(effective.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(
            effective.reasoning_effort_dispatch,
            gents_protocol::node_readiness::ReasoningEffortBinding::DroppedUnsupported {
                effort: "medium".to_string(),
                advertised: Some(vec!["low".to_string()]),
            }
        );
    }

    #[test]
    fn an_unsupported_tier_is_refused_rather_than_bound() {
        assert!(validate_service_tier(
            BackendProviderKind::AnthropicApiKey,
            Some(ServiceTier::Fast)
        )
        .is_err());
        assert!(validate_service_tier(BackendProviderKind::AnthropicApiKey, None).is_ok());
        assert!(validate_service_tier(
            BackendProviderKind::OpenAiCompatible,
            Some(ServiceTier::Fast)
        )
        .is_ok());
    }

    fn agent_with_wire(openai_wire_api: OpenAiWireApi) -> ResolvedAgent {
        let node = stub_node();
        let binding =
            gents_store::identity::provision_agent_identity(node.identity.as_ref()).unwrap();
        let agent_identity =
            gents_store::identity::resolve_agent_identity(node.identity.as_ref(), &binding)
                .unwrap();
        let agent_did = binding.agent_did;
        ResolvedAgent {
            configuration: crate::resolved::ResolvedConfiguration::Static,
            profile_id: None,
            agent_did,
            display_name: None,
            agent_identity,
            node,
            backend_id: Some("backend-general".to_string()),
            backend_provider_kind: BackendProviderKind::OpenAiCompatible,
            openai_wire_api,
            backend_endpoint: "http://127.0.0.1:8999/v1".to_string(),
            backend_auth: gents_documents::BackendAuth::Unauthenticated,
            claude_platform: None,
            client_version: None,
            model_name: DEFAULT_MODEL_NAME.to_string(),
            service_tier: None,
            replay_plaintext_reasoning: false,
            resolved_reasoning_efforts: None,
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            max_turns: DEFAULT_MAX_TURNS,
            max_turns_provenance: MaxTurnsProvenance::Default,
            system_prompt: "system".to_string(),
            message_time_mode: Default::default(),
            compaction: None,
            compaction_inference: None,
            max_total_tokens: None,
            max_invalid_tool_calls: gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS,
            repeated_tool_failure_limit:
                gents_loop::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT,
            max_request_retries: gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES,
            stream_batch_ms: DEFAULT_STREAM_BATCH_MS,
            stream_liveness_timeout: Duration::from_secs(DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS),
            provider_idle_timeout: Duration::from_secs(DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS),
            title_timeout: Duration::from_secs(DEFAULT_TITLE_TIMEOUT_SECS),
            deadline_duration: Duration::from_secs(DEFAULT_DEADLINE_DURATION_SECS),
            completion_retry: CompletionRetryProfileFields::default(),
            sampling: SamplingConfig::default(),
            skills: Vec::new(),
            oauth_pool: Vec::new(),
            request_workers: None,
            wait_cap: None,
        }
    }

    #[test]
    fn an_account_pool_change_recreates_the_agent_slot() {
        let agent = agent_with_wire(OpenAiWireApi::ChatCompletions);
        let mut grown = agent.clone();
        grown.oauth_pool = vec!["claude-a".to_string(), "claude-b".to_string()];
        let mut shrunk = grown.clone();
        shrunk.oauth_pool.pop();
        let fingerprint = crate::connection_fingerprint::agent_slot_fingerprint;
        assert_ne!(fingerprint(&agent), fingerprint(&grown));
        assert_ne!(fingerprint(&grown), fingerprint(&shrunk));
        assert_eq!(fingerprint(&grown), fingerprint(&grown.clone()));
    }

    #[test]
    fn resolve_backend_api_key_errors_when_env_var_named_but_unset() {
        let mut agent = agent_with_wire(OpenAiWireApi::ChatCompletions);
        agent.agent_did = "agent-alpha".to_string();
        agent.backend_auth = gents_documents::BackendAuth::Environment {
            variable: "GENTS_CONFIG_TEST_KEY_MISSING_1338_NEVER_SET".into(),
        };

        let error = agent
            .resolve_backend_api_key()
            .expect_err("a named-but-unset env var must hard error");
        let message = error.to_string();
        assert!(
            message.contains("backend-general"),
            "error must name the backend: {message}"
        );
        assert!(
            message.contains("agent-alpha"),
            "error must name the agent: {message}"
        );
        assert!(
            message.contains("GENTS_CONFIG_TEST_KEY_MISSING_1338_NEVER_SET"),
            "error must name the environment variable: {message}"
        );
    }

    #[test]
    fn resolve_backend_api_key_none_when_no_env_var_configured() {
        let agent = agent_with_wire(OpenAiWireApi::ChatCompletions);
        assert_eq!(
            agent
                .resolve_backend_api_key()
                .expect("no key configured is not an error"),
            None
        );
    }

    #[test]
    fn debug_distinguishes_openai_wire_api_for_reconcile_fingerprint() {
        let chat = format!("{:?}", agent_with_wire(OpenAiWireApi::ChatCompletions));
        let responses = format!("{:?}", agent_with_wire(OpenAiWireApi::Responses));
        assert_ne!(
            chat, responses,
            "openai_wire_api must be in ResolvedAgent Debug so the runtime fingerprint \
             changes when the wire API changes"
        );
        assert!(chat.contains("ChatCompletions"));
        assert!(responses.contains("Responses"));
    }

    #[test]
    fn backend_catalog_selects_the_modeled_discovery_catalog() {
        use gents_lean_vocab::families::configuration_scope_discovery::CatalogObservation;

        gents_lean_vocab::families::configuration_scope_discovery::replay(|i| {
            assert!(
                i.requested_credentials
                    .as_deref()
                    .is_none_or(|node| node == i.requested_owner),
                "{i:?}: a node OAuth backend is scoped to its owner node"
            );
            let auth = match i.requested_credentials {
                Some(_) => serde_json::json!({"kind": "node_oauth"}),
                None => serde_json::json!({"kind": "api_key", "key": "shared"}),
            };
            let backend: gents_documents::InferenceBackend =
                serde_json::from_value(serde_json::json!({
                    "node_did": i.requested_owner,
                    "backend_id": i.requested_backend,
                    "name": "Backend",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": "https://backend.example",
                    "auth": auth,
                }))
                .unwrap();
            let observation: gents_documents::InferenceBackendObservation =
                serde_json::from_value(serde_json::json!({
                    "backend_id": "backend",
                    "catalogs": [{
                        "node_did": i.observed_credentials,
                        "observed_at": "2026-01-01T00:00:00Z",
                        "models": [{
                            "model_name": "advertised",
                            "display_name": null,
                            "context_window": null,
                            "max_context_window": null,
                            "max_output_tokens": null,
                            "reasoning_efforts": null,
                        }],
                    }],
                    "probe_status": null,
                    "last_probe": null,
                }))
                .unwrap();
            backend_catalog(&backend, Some(&observation))
                .unwrap()
                .map(|catalog| CatalogObservation {
                    backend_id: observation.backend_id.clone(),
                    credential_node: catalog.node_did.clone(),
                    model_names_with_unknown_capabilities: catalog
                        .models
                        .iter()
                        .filter(|model| model.reasoning_efforts.is_none())
                        .map(|model| model.model_name.clone())
                        .collect(),
                })
        });
    }

    #[test]
    fn advertised_model_for_profile_matches_the_modeled_catalog_policy() {
        gents_lean_vocab::families::configuration_scope_model_advertisement::replay(|i| {
            let backend: gents_documents::InferenceBackend =
                serde_json::from_value(serde_json::json!({
                    "node_did": "alice",
                    "backend_id": "backend",
                    "name": "Backend",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": "http://127.0.0.1:4011/v1",
                    "auth": {"kind": "api_key", "key": "stub"},
                }))
                .unwrap();
            let profile: gents_documents::InferenceProfile =
                serde_json::from_value(serde_json::json!({
                    "node_did": "alice",
                    "profile_id": "profile",
                    "backend_id": "backend",
                    "model_name": i.requested,
                }))
                .unwrap();
            let observation = i.catalog_present.then(|| {
                let models: Vec<_> = i
                    .advertised_models
                    .iter()
                    .map(|model_name| {
                        serde_json::json!({
                            "model_name": model_name,
                            "display_name": null,
                            "context_window": null,
                            "max_context_window": null,
                            "max_output_tokens": null,
                            "reasoning_efforts": null,
                        })
                    })
                    .collect();
                serde_json::from_value::<gents_documents::InferenceBackendObservation>(
                    serde_json::json!({
                        "backend_id": "backend",
                        "catalogs": [{
                            "node_did": null,
                            "observed_at": "2026-01-01T00:00:00Z",
                            "models": models,
                        }],
                        "probe_status": null,
                        "last_probe": null,
                    }),
                )
                .unwrap()
            });
            match advertised_model_for_profile(&backend, &profile, observation.as_ref()) {
                Ok(None) => "uncataloged".to_owned(),
                Ok(Some(_)) => "matched".to_owned(),
                Err(error) if error.to_string().contains("ambiguous advertised model") => {
                    "ambiguous".to_owned()
                }
                Err(_) => "rejected".to_owned(),
            }
        });
    }

    #[test]
    fn max_turns_provenance_descriptions_avoid_rust_internals_and_point_to_execution_config() {
        for provenance in [
            MaxTurnsProvenance::Default,
            MaxTurnsProvenance::ExecutionProfile,
            MaxTurnsProvenance::BuilderOverride,
        ] {
            let description = provenance.describe();
            assert!(
                !description.contains("AgentBuilder") && !description.contains("::"),
                "provenance description must not leak Rust internals: {description}"
            );
            assert!(
                description.contains("InferenceExecution"),
                "provenance description must name InferenceExecution: {description}"
            );
        }
        for provenance in [
            MaxTurnsProvenance::Default,
            MaxTurnsProvenance::ExecutionProfile,
        ] {
            let description = provenance.describe();
            assert!(
                description.contains(r#"config ["help","execution"]"#),
                "document-configurable provenance must point to execution help: {description}"
            );
        }
    }
}

#[cfg(test)]
mod pushdown_tests;
