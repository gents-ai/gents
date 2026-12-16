//! A provider model under admission: each call holds a permit from its
//! backend's pool, and the permit's terminal records what the call used.

use async_stream::try_stream;
use futures::StreamExt;
use gents_documents::inference_defaults::ReasoningEffort;
use gents_loop::error::ProviderReport;
use gents_loop::provider::completion::{
    CachedInputTokensObservation, CompletionRequest, StreamEnd,
};
use gents_loop::provider::error::CompletionError;
use gents_loop::provider::streaming::{ModelStream, RawStreamingChoice};
use gents_loop::provider::usage::charged_usage;
use gents_loop::provider::{ProviderClient, ProviderModel};
use gents_loop::provider_call::ProviderCall;
use gents_protocol::usage::TokenUsage;

use crate::admission::stream_guard::{finish_guard, StreamGuardLifecycle};
use crate::admission::{
    AdmissionError, AdmissionRegistry, AdmittedCallError, AdmittedCompletionModel,
    ProviderCallUsage,
};

impl From<AdmissionError> for CompletionError {
    fn from(error: AdmissionError) -> Self {
        CompletionError::ProviderError(error.0)
    }
}

fn admitted_call_error(error: AdmittedCallError<CompletionError>) -> CompletionError {
    match error {
        AdmittedCallError::Admission(error) => error.into(),
        AdmittedCallError::Provider(error) => error,
    }
}

/// The agent's model admitted through `connection`: calls are attributed to
/// its profile and signer, and each call's permit records its provider-limit
/// verdict under the agent's rate-limit wait cap, which the owned loop driving
/// the model holds.
pub fn admitted_model<C>(
    client: C,
    admission: AdmissionRegistry,
    connection: String,
    agent: &crate::resolved::ResolvedAgent,
    separate_reasoning: bool,
) -> AdmittedCompletionModel<C::CompletionModel>
where
    C: ProviderClient,
{
    let mut admitted = AdmittedCompletionModel::new(
        client.completion_model(&agent.model_name),
        admission,
        connection,
        agent.completion_retry.max_rate_limit_wait(),
    );
    admitted.model_name = Some(agent.model_name.clone());
    admitted.profile_id = agent.profile_id.clone();
    admitted.reasoning_effort = agent.sampling.reasoning_effort;
    admitted.separate_reasoning = separate_reasoning;
    admitted.agent_signer = agent.agent_identity.managed_agent_signer();
    admitted
}

#[derive(Clone)]
struct EffortRefusalContext {
    profile_id: String,
    model_name: String,
    reasoning_effort: ReasoningEffort,
}

impl EffortRefusalContext {
    fn for_model<M>(model: &AdmittedCompletionModel<M>) -> Option<Self> {
        Some(Self {
            profile_id: model.profile_id.clone()?,
            model_name: model.model_name.clone()?,
            reasoning_effort: model.reasoning_effort?,
        })
    }
}

fn enrich_effort_refusal(
    context: Option<&EffortRefusalContext>,
    error: CompletionError,
) -> CompletionError {
    let Some(context) = context else {
        return error;
    };
    let provider_text = error.to_string();
    let Some(rejection) =
        ProviderReport::classify_failure_text(&provider_text).reasoning_effort_rejected
    else {
        return error;
    };
    let mut message = format!(
        "profile {}: reasoning_effort '{}' isn't accepted by {}",
        context.profile_id,
        context.reasoning_effort.as_str(),
        context.model_name,
    );
    if let Some(accepted) = format_effort_choices(&rejection.accepted) {
        message.push_str("; it accepts ");
        message.push_str(&accepted);
    }
    message.push_str(". Provider response: ");
    message.push_str(&provider_text);
    CompletionError::ProviderError(message)
}

fn format_effort_choices(accepted: &[String]) -> Option<String> {
    match accepted {
        [] => None,
        [one] => Some(one.clone()),
        [first, second] => Some(format!("{first} or {second}")),
        [head @ .., last] => Some(format!("{} or {last}", head.join(", "))),
    }
}

fn map_stream_errors(stream: ModelStream, context: Option<EffortRefusalContext>) -> ModelStream {
    let Some(context) = context else {
        return stream;
    };
    stream
        .map(move |item| item.map_err(|error| enrich_effort_refusal(Some(&context), error)))
        .boxed()
}

impl<M> ProviderModel for AdmittedCompletionModel<M>
where
    M: ProviderModel,
{
    async fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        let context = EffortRefusalContext::for_model(self);
        let provider_context = context.clone();
        let inner = &self.inner;
        let provider = async move {
            inner
                .stream(request, call)
                .await
                .map_err(|error| enrich_effort_refusal(provider_context.as_ref(), error))
        };
        let (stream, permit) = self
            .admit(call, provider)
            .await
            .map_err(admitted_call_error)?;
        let stream = map_stream_errors(stream, context);
        Ok(hold_stream_guard(stream, permit, self.separate_reasoning))
    }
}

/// Budget counters and durable admission counters come from the same
/// observation: `end` is charged by the usage this returns.
fn charge(end: &mut StreamEnd, separate_reasoning: bool) -> TokenUsage {
    let observed = if separate_reasoning {
        end.token_usage.with_separate_reasoning()
    } else {
        end.token_usage
    };
    end.usage = charged_usage(observed);
    observed
}

/// `stream` holding `guard` until it ends: the guard's terminal is recorded
/// before the response's end is yielded.
pub(crate) fn hold_stream_guard<G>(
    stream: ModelStream,
    guard: G,
    separate_reasoning: bool,
) -> ModelStream
where
    G: StreamGuardLifecycle + Send + Unpin + 'static,
{
    let guarded = try_stream! {
        let mut inner = stream;
        let mut guard = Some(guard);
        while let Some(item) = inner.next().await {
            match item {
                Ok(mut item) => {
                    if let Some(guard) = guard.as_mut() {
                        guard.observe_progress();
                        if is_token(&item) {
                            guard.mark_first_token();
                        }
                    }
                    if let RawStreamingChoice::FinalResponse(end) = &mut item {
                        if let Some(mut terminal_guard) = guard.take() {
                            let observed = charge(end, separate_reasoning);
                            terminal_guard.mark_stream_success(
                                Some(ProviderCallUsage(observed)),
                                end.cached_input_tokens,
                            );
                            // The owned loop charges from the terminal item, while
                            // crash rehydrate charges from the InferenceCall row:
                            // persist before publishing so the two cannot diverge.
                            finish_guard(terminal_guard).await?;
                        }
                    }
                    yield item;
                }
                Err(error) => {
                    if let Some(mut terminal_guard) = guard.take() {
                        terminal_guard.mark_stream_error(&error.to_string());
                        finish_guard(terminal_guard).await?;
                    }
                    Err(error)?;
                }
            }
        }
        if let Some(mut terminal_guard) = guard.take() {
            terminal_guard.mark_stream_success(None, CachedInputTokensObservation::NotAvailable);
            finish_guard(terminal_guard).await?;
        }
    };
    guarded.boxed()
}

/// A provider client yields nothing for response headers and keep-alives, so
/// any item that carries content the model generated is a token.
fn is_token(item: &RawStreamingChoice<StreamEnd>) -> bool {
    match item {
        RawStreamingChoice::Message(text) => !text.is_empty(),
        RawStreamingChoice::ReasoningDelta { reasoning, .. } => !reasoning.is_empty(),
        RawStreamingChoice::FinalResponse(_) | RawStreamingChoice::MessageId(_) => false,
        RawStreamingChoice::ToolCall(_)
        | RawStreamingChoice::ToolCallDelta { .. }
        | RawStreamingChoice::Reasoning { .. } => true,
    }
}

#[cfg(test)]
mod call_tests;
#[cfg(test)]
mod usage_tests;
