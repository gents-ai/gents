//! A provider model under admission: each call holds a permit from its
//! backend's pool, and the permit's terminal records what the call used.

use async_stream::try_stream;
use futures::StreamExt;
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
    admitted.separate_reasoning = separate_reasoning;
    admitted.agent_signer = agent.agent_identity.managed_agent_signer();
    admitted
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
        let (stream, permit) = self
            .admit(call, self.inner.stream(request, call))
            .await
            .map_err(admitted_call_error)?;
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
        let mut saw_visible_output = false;
        while let Some(item) = inner.next().await {
            match item {
                Ok(mut item) => {
                    saw_visible_output |= is_visible_output(&item);
                    if let Some(guard) = guard.as_mut() {
                        guard.observe_progress();
                        if is_token(&item) {
                            guard.mark_first_token();
                        }
                    }
                    if let RawStreamingChoice::FinalResponse(end) = &mut item {
                        if let Some(mut terminal_guard) = guard.take() {
                            let observed = charge(end, separate_reasoning);
                            let usage = Some(ProviderCallUsage(observed));
                            if !saw_visible_output && terminal_guard.stream_output_limit() {
                                terminal_guard.mark_stream_error_with_usage(
                                    gents_loop::completion_retry::EMPTY_OUTPUT_LIMIT_REASON,
                                    usage,
                                    end.cached_input_tokens,
                                );
                            } else {
                                terminal_guard.mark_stream_success(usage, end.cached_input_tokens);
                            }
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
            if !saw_visible_output && terminal_guard.stream_output_limit() {
                terminal_guard.mark_stream_error(
                    gents_loop::completion_retry::EMPTY_OUTPUT_LIMIT_REASON,
                );
            } else {
                terminal_guard
                    .mark_stream_success(None, CachedInputTokensObservation::NotAvailable);
            }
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

fn is_visible_output(item: &RawStreamingChoice<StreamEnd>) -> bool {
    match item {
        RawStreamingChoice::Message(text) => !text.trim().is_empty(),
        RawStreamingChoice::ToolCall(_) => true,
        RawStreamingChoice::FinalResponse(_)
        | RawStreamingChoice::MessageId(_)
        | RawStreamingChoice::ToolCallDelta { .. }
        | RawStreamingChoice::Reasoning { .. }
        | RawStreamingChoice::ReasoningDelta { .. } => false,
    }
}

#[cfg(test)]
mod call_tests;
#[cfg(test)]
mod usage_tests;
