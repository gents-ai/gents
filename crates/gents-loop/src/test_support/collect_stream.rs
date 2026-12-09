use futures::StreamExt;

use crate::provider::completion::{CompletionRequest, StreamEnd};
use crate::provider::error::CompletionError;
use crate::provider::streaming::RawStreamingChoice;
use crate::provider::ProviderModel;
use crate::provider_call::ProviderCall;

/// A model's answer read to the end of its stream.
#[derive(Debug, Default)]
pub struct Collected {
    pub text: String,
    pub end: StreamEnd,
}

/// `model`'s stream for `request`, read to its end or its first failure.
pub async fn collect_stream<M>(
    model: &M,
    request: &CompletionRequest,
    call: &ProviderCall,
) -> Result<Collected, CompletionError>
where
    M: ProviderModel,
{
    let mut stream = model.stream(request, call).await?;
    let mut collected = Collected::default();
    while let Some(item) = stream.next().await {
        match item? {
            RawStreamingChoice::Message(text) => collected.text.push_str(&text),
            RawStreamingChoice::FinalResponse(end) => collected.end = end,
            _ => {}
        }
    }
    Ok(collected)
}
