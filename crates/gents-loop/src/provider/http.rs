use std::future::Future;

use bytes::Bytes;
use futures::stream::BoxStream;
use http::StatusCode;

use crate::provider_call::ProviderCall;

pub use http::{HeaderMap, HeaderValue, Request, Response, Uri};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Http error: {0}")]
    Protocol(#[from] http::Error),
    #[error("Invalid status code: {0}")]
    InvalidStatusCode(StatusCode),
    #[error("Invalid status code {0} with message: {1}")]
    InvalidStatusCodeWithMessage(StatusCode, String),
    #[error("Invalid content type was returned: {0:?}")]
    InvalidContentType(HeaderValue),
    #[error("Http client error: {0}")]
    Instance(#[from] Box<dyn std::error::Error + Send + Sync + 'static>),
}

impl Error {
    /// The HTTP status a provider answered with, when the failure is its answer.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::InvalidStatusCode(status) | Self::InvalidStatusCodeWithMessage(status, _) => {
                Some(*status)
            }
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub type BoxedStream = BoxStream<'static, Result<Bytes>>;

pub type StreamingResponse = Response<BoxedStream>;

/// The HTTP exchange a provider client is built over, with request and
/// response bodies as bytes. A layer (capture, credentials, limit headers,
/// body rewriting) implements this over the transport beneath it.
///
/// Each send receives the [`ProviderCall`] it belongs to and passes it to the
/// transport beneath.
pub trait Transport: Send + Sync {
    fn send_streaming(
        &self,
        call: &ProviderCall,
        request: Request<Bytes>,
    ) -> impl Future<Output = Result<StreamingResponse>> + Send;
}
