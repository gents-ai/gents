use gents_documents::inference_defaults::ReasoningEffort;
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::openai_wire::OpenAiWireApi;

/// Parameters for an isolated, tool-free call. No agent sampling extensions
/// or session history are carried into the request.
pub fn profile_call_params(
    inference: &crate::resolved::ResolvedInference,
    limit: u64,
) -> anyhow::Result<Option<serde_json::Value>> {
    use gents_loop::claude_messages_body::{
        ClaudeRequestContext, CLAUDE_REQUEST_PARAM, MAX_TOKENS_OVERRIDE_PARAM, SESSION_KEY_PARAM,
    };
    let backend = &inference.backend;
    let kind = backend.provider_kind;
    let wire = OpenAiWireApi::effective_for_provider(kind, backend.openai_wire_api);
    let advertised = inference.resolved_reasoning_efforts();
    let effort = crate::backends::setup::sent_reasoning_effort(
        kind,
        wire,
        &backend.endpoint,
        advertised.as_deref(),
        inference.profile.reasoning_effort,
    );
    let params = gents_loop::compaction::merge_optional_params(
        reasoning_profile_params(kind, wire, effort),
        provider_additional_params(kind, wire, &backend.endpoint),
    );
    let params = authoritative_reasoning_capabilities(params, kind, advertised.as_deref());
    if !kind.uses_messages_wire() {
        return Ok(params);
    }
    // Each call is its own one-shot prompt, never a turn on the caller's
    // session. Route the host cap through Claude's catalog-clamped override.
    let run = uuid::Uuid::new_v4().to_string();
    let mut context = ClaudeRequestContext::client_turn(&run);
    context.origin.kind = gents_claude::origin::Kind::OneShot;
    context.prompt_key.clone_from(&run);
    let mut params = params.unwrap_or_else(|| serde_json::json!({}));
    params[CLAUDE_REQUEST_PARAM] = context.to_param()?;
    params[SESSION_KEY_PARAM] = run.into();
    params[MAX_TOKENS_OVERRIDE_PARAM] = limit.into();
    Ok(Some(params))
}

/// Maps the inference profile's reasoning effort into each provider's wire
/// contract (`Runtime.CompletionParameters.reasoning`). An absent profile
/// setting injects no reasoning default, except ChatGPT Codex.
///
/// vLLM only emits chain-of-thought in `message.reasoning` when the request
/// carries `chat_template_kwargs={"enable_thinking": true}`; hosted
/// OpenAI-compatible servers reject that key, so it goes only to a `Vllm`
/// backend. The params are serialized flat into the completion body, so every
/// key reaches the server at the top level.
pub fn reasoning_profile_params(
    kind: BackendProviderKind,
    wire_api: OpenAiWireApi,
    reasoning_effort: Option<ReasoningEffort>,
) -> Option<serde_json::Value> {
    let Some(reasoning_effort) = reasoning_effort else {
        // Profile plumbing may override Codex's shipped `medium` default,
        // never silently drop it.
        return matches!(kind, BackendProviderKind::ChatGptCodex).then(|| {
            serde_json::json!({
                "reasoning": { "effort": ReasoningEffort::Medium.as_str() }
            })
        });
    };
    match (kind, wire_api) {
        (BackendProviderKind::Vllm, OpenAiWireApi::ChatCompletions) => {
            let mut kwargs = serde_json::Map::from_iter([(
                "enable_thinking".to_string(),
                serde_json::Value::Bool(reasoning_effort != ReasoningEffort::None),
            )]);
            if reasoning_effort != ReasoningEffort::None {
                kwargs.insert(
                    "reasoning_effort".to_string(),
                    serde_json::Value::String(reasoning_effort.as_str().to_string()),
                );
            }
            Some(serde_json::json!({ "chat_template_kwargs": kwargs }))
        }
        (BackendProviderKind::OpenAiCompatible, OpenAiWireApi::ChatCompletions) => {
            Some(serde_json::json!({ "reasoning_effort": reasoning_effort.as_str() }))
        }
        (
            BackendProviderKind::OpenAiCompatible | BackendProviderKind::Vllm,
            OpenAiWireApi::Responses,
        )
        | (BackendProviderKind::OpenRouter, _)
        | (BackendProviderKind::ChatGptCodex, _) => Some(serde_json::json!({
            "reasoning": { "effort": reasoning_effort.as_str() }
        })),
        // Grok models 400 on a forced reasoning.effort.
        (BackendProviderKind::XaiGrokOAuth, _) => None,
        (BackendProviderKind::GoogleAiUltra, _) => Some(serde_json::json!({
            "generation_config": { "thinking_level": reasoning_effort.as_str() }
        })),
        (
            BackendProviderKind::ClaudeCliSubscription
            | BackendProviderKind::AnthropicApiKey
            | BackendProviderKind::AnthropicCompatible
            | BackendProviderKind::ClaudeBedrock
            | BackendProviderKind::ClaudeVertex
            | BackendProviderKind::ClaudeFoundry
            | BackendProviderKind::ClaudeAnthropicAws
            | BackendProviderKind::ClaudeMantle
            | BackendProviderKind::ClaudeGoogleCloud
            | BackendProviderKind::ClaudeGateway,
            _,
        ) => Some(serde_json::json!({
            "output_config": { "effort": reasoning_effort.as_str() }
        })),
    }
}

/// xAI and OpenAI retain Responses requests by default, so API-key backends at
/// those endpoints ask for `store: false` (`PromptAssembly.ResponsesStorage.storage`).
/// xAI also requests encrypted reasoning unconditionally; OpenAI rejects that
/// include on non-reasoning models, so the Responses codec adds it only when
/// `reasoning` is set.
pub fn provider_additional_params(
    kind: BackendProviderKind,
    wire: gents_loop::openai_wire::OpenAiWireApi,
    endpoint: &str,
) -> Option<serde_json::Value> {
    match kind {
        BackendProviderKind::OpenAiCompatible
            if wire == gents_loop::openai_wire::OpenAiWireApi::Responses
                && crate::backends::setup::is_xai_api_endpoint(endpoint) =>
        {
            Some(serde_json::json!({
                "store": false,
                "include": [gents_loop::provider_patches::ENCRYPTED_REASONING_INCLUDE],
            }))
        }
        BackendProviderKind::OpenAiCompatible
            if wire == gents_loop::openai_wire::OpenAiWireApi::Responses
                && crate::backends::setup::is_openai_api_endpoint(endpoint) =>
        {
            Some(serde_json::json!({
                "store": false,
            }))
        }
        BackendProviderKind::OpenAiCompatible | BackendProviderKind::Vllm => None,
        BackendProviderKind::OpenRouter => Some(serde_json::json!({
            "provider": { "require_parameters": true }
        })),
        BackendProviderKind::ChatGptCodex
        | BackendProviderKind::XaiGrokOAuth
        | BackendProviderKind::GoogleAiUltra
        | BackendProviderKind::ClaudeCliSubscription
        | BackendProviderKind::AnthropicApiKey
        | BackendProviderKind::AnthropicCompatible
        | BackendProviderKind::ClaudeBedrock
        | BackendProviderKind::ClaudeVertex
        | BackendProviderKind::ClaudeFoundry
        | BackendProviderKind::ClaudeAnthropicAws
        | BackendProviderKind::ClaudeMantle
        | BackendProviderKind::ClaudeGoogleCloud
        | BackendProviderKind::ClaudeGateway => None,
    }
}

pub fn authoritative_reasoning_capabilities(
    params: Option<serde_json::Value>,
    kind: BackendProviderKind,
    advertised: Option<&[ReasoningEffort]>,
) -> Option<serde_json::Value> {
    if !kind.uses_messages_wire() {
        return params;
    }
    let mut params = params.unwrap_or_else(|| serde_json::json!({}));
    params[crate::clients::claude_messages::ADVERTISED_REASONING_EFFORTS_PARAM] = advertised
        .map_or(serde_json::Value::Null, |values| {
            serde_json::Value::Array(
                values
                    .iter()
                    .map(|value| serde_json::Value::String(value.as_str().to_string()))
                    .collect(),
            )
        });
    Some(params)
}
