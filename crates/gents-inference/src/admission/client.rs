#[cfg(feature = "provider-clients")]
use std::future::Future;
use std::sync::Arc;

use super::controller::PendingCallMetadata;
#[cfg(feature = "provider-clients")]
use super::permit::AdmissionPermit;
use super::AdmissionRegistry;
use gents_loop::provider_call::admission::AdmissionCallContext;
#[cfg(feature = "provider-clients")]
use gents_loop::provider_call::ProviderCall;

#[cfg(feature = "provider-clients")]
const CANCELLED_BY_INTERRUPT_MSG: &str = "inference cancelled by request interrupt";

/// Admission refused, cancelled, or could not record a provider call.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AdmissionError(pub(crate) String);

/// A provider call that did not complete under admission.
#[cfg(feature = "provider-clients")]
#[derive(Debug)]
pub(crate) enum AdmittedCallError<E> {
    Admission(AdmissionError),
    Provider(E),
}

/// A provider model admitted through the backend it was built for.
/// `connection` attributes calls only; after a connection change, calls
/// through this model still share the backend's pool and finish on that
/// connection.
#[derive(Clone)]
pub struct AdmittedCompletionModel<M> {
    pub(crate) inner: M,
    admission: AdmissionRegistry,
    connection: Arc<str>,
    pub(crate) model_name: Option<String>,
    pub(crate) profile_id: Option<String>,
    pub(crate) reasoning_effort: Option<gents_documents::inference_defaults::ReasoningEffort>,
    /// The agent's rate-limit wait cap, which the owned loop driving this
    /// model holds; each call's permit records its provider-limit verdict
    /// under it.
    max_rate_limit_wait: std::time::Duration,
    pub(crate) separate_reasoning: bool,
    pub agent_signer: Option<gents_store::identity::ManagedAgentSigner>,
}

impl<M> AdmittedCompletionModel<M> {
    pub fn new(
        inner: M,
        admission: AdmissionRegistry,
        connection: impl Into<Arc<str>>,
        max_rate_limit_wait: std::time::Duration,
    ) -> Self {
        Self {
            inner,
            admission,
            connection: connection.into(),
            model_name: None,
            profile_id: None,
            reasoning_effort: None,
            max_rate_limit_wait,
            separate_reasoning: false,
            agent_signer: None,
        }
    }

    /// Run one provider call under an admission permit, racing the request's
    /// interrupt token. On success the caller owns the permit's terminal.
    #[cfg(feature = "provider-clients")]
    pub(crate) async fn admit<T, E>(
        &self,
        call: &ProviderCall,
        provider: impl Future<Output = Result<T, E>>,
    ) -> Result<(T, AdmissionPermit), AdmittedCallError<E>>
    where
        E: std::fmt::Display,
    {
        let mut permit = self
            .admission
            .acquire_call_with_signer(
                call.admission.as_ref(),
                &self.connection,
                self.model_name.as_deref(),
                self.profile_id.as_deref(),
                self.max_rate_limit_wait,
                self.agent_signer.clone(),
            )
            .await
            .map_err(AdmittedCallError::Admission)?;
        permit.observe_provider_activity(crate::rendered_request::scope::current_attempt_activity(
            call.capture.as_ref(),
        ));
        let result = match call
            .admission
            .as_ref()
            .and_then(|context| context.inference_token().cloned())
        {
            Some(token) => {
                nuclei::select! {
                    biased;
                    _ = token.cancelled() => {
                        permit.mark_interrupted();
                        return Err(AdmittedCallError::Admission(AdmissionError(
                            CANCELLED_BY_INTERRUPT_MSG.into(),
                        )));
                    }
                    result = provider => result,
                }
            }
            None => provider.await,
        };
        match result {
            Ok(value) => Ok((value, permit)),
            Err(error) => {
                let _ = permit.finish_failure(&error.to_string()).await;
                Err(AdmittedCallError::Provider(error))
            }
        }
    }
}

/// The pending call admission records for the next call under `context`.
pub(super) fn next_call(
    context: &AdmissionCallContext,
    runtime_instance_id: &str,
    model_name: Option<&str>,
    profile_id: Option<&str>,
    max_rate_limit_wait: std::time::Duration,
    agent_signer: Option<gents_store::identity::ManagedAgentSigner>,
) -> PendingCallMetadata {
    let (call_seq, join) = context.mint(uuid::Uuid::new_v4().to_string());
    PendingCallMetadata {
        agent_signer,
        call_id: join.call_id,
        runtime_instance_id: runtime_instance_id.to_string(),
        request_id: context.request_id().to_owned(),
        request_doc_id: context.request_doc_id().to_owned(),
        request_purpose: context.request_purpose(),
        session_id: context.session_id().to_owned(),
        requester_did: context.requester_did().map(str::to_owned),
        model_name: model_name.map(str::to_owned),
        profile_id: profile_id.map(str::to_owned),
        max_rate_limit_wait,
        call_seq,
        backend_id: context.backend_id().to_owned(),
        agent_did: context.agent_did().to_owned(),
        node_did: context.node_did().to_owned(),
        call_kind: context.call_kind(),
        attempt: context.attempt(),
    }
}
