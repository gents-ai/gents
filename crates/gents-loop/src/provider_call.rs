use std::fmt;
use std::sync::Arc;

use crate::provider_input::routing_affinity::RoutingAffinity;

pub mod admission;

/// What one provider call carries into the client that makes it. The owner
/// of an execution supplies its capture scope and admission; the loop adds
/// each dispatch's routing affinity. The model and its transport stack
/// receive it with each call.
#[derive(Clone, Default)]
pub struct ProviderCall {
    /// The field unsigned reasoning text is replayed in on the Chat
    /// Completions wire, when the provider reads one.
    pub chat_reasoning: Option<crate::openai_chat_wire::ChatReasoningField>,
    pub routing_affinity: Option<Arc<RoutingAffinity>>,
    pub capture: Option<Arc<crate::rendered_request::scope::RequestCaptureScope>>,
    pub admission: Option<admission::AdmissionCallContext>,
    /// The stored files this request's messages name.
    pub files: Option<Arc<crate::request_files::RequestFiles>>,
}

impl fmt::Debug for ProviderCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderCall")
            .field("routing_affinity", &self.routing_affinity.is_some())
            .field("capture", &self.capture.is_some())
            .field("admission", &self.admission.is_some())
            .field("files", &self.files.is_some())
            .finish()
    }
}
