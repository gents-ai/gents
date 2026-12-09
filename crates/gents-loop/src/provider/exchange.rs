//! One provider exchange over a [`Transport`]: an event stream decoded as it
//! arrives.

use bytes::Bytes;
use futures::StreamExt;

use super::error::CompletionError;
use super::http::{HeaderValue, Request, Transport};
use super::sse::{check_response, decode, EventDecoder, EVENT_STREAM};
use super::streaming::ModelStream;
use crate::provider_call::ProviderCall;

/// `request` answered as an event stream decoded by `decoder`. The request is
/// sent when the stream is first polled, and a failure to open it is the
/// stream's first item, so a call fails the same way before and after its
/// first event.
pub fn event_stream<T, D>(
    transport: T,
    call: ProviderCall,
    mut request: Request<Bytes>,
    decoder: D,
) -> ModelStream
where
    T: Transport + 'static,
    D: EventDecoder,
{
    request
        .headers_mut()
        .entry(http::header::ACCEPT)
        .or_insert(HeaderValue::from_static(EVENT_STREAM));
    async_stream::stream! {
        let opened = transport
            .send_streaming(&call, request)
            .await
            .and_then(check_response);
        let response = match opened {
            Ok(response) => response,
            Err(error) => {
                yield Err(CompletionError::HttpError(error));
                return;
            }
        };
        let mut items = decode(response.into_body(), decoder);
        while let Some(item) = items.next().await {
            yield item;
        }
    }
    .boxed()
}
