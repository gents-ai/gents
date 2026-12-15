use std::future::Future;

use super::completion::CompletionRequest;
use super::error::CompletionError;
use super::streaming::{CompletionStream, ModelStream};
use crate::provider_call::ProviderCall;

/// A completion model over one provider wire. Each call receives the
/// [`ProviderCall`] it belongs to and passes it to its transport.
pub trait ProviderModel: Clone + Send + Sync + 'static {
    fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> impl Future<Output = Result<ModelStream, CompletionError>> + Send;

    /// The stream as the loop drives it.
    fn completion_stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> impl Future<Output = Result<CompletionStream, CompletionError>> + Send {
        async move { Ok(CompletionStream::new(self.stream(request, call).await?)) }
    }
}

/// What builds the [`ProviderModel`] of a provider by its model name.
pub trait ProviderClient {
    type CompletionModel: ProviderModel;

    fn completion_model(&self, model: &str) -> Self::CompletionModel;
}

pub(crate) trait DynProviderModel: Send + Sync {
    fn completion_stream<'a>(
        &'a self,
        request: &'a CompletionRequest,
        call: &'a ProviderCall,
    ) -> crate::tool::BoxFuture<'a, Result<CompletionStream, CompletionError>>;
}

impl<M> DynProviderModel for M
where
    M: ProviderModel,
{
    #[inline(never)]
    fn completion_stream<'a>(
        &'a self,
        request: &'a CompletionRequest,
        call: &'a ProviderCall,
    ) -> crate::tool::BoxFuture<'a, Result<CompletionStream, CompletionError>> {
        Box::pin(ProviderModel::completion_stream(self, request, call))
    }
}
