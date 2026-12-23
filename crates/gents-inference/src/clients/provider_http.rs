use std::future::Future;
#[cfg(feature = "embedded-node")]
use std::sync::Arc;

use bytes::Bytes;
use chrono::Utc;
#[cfg(feature = "embedded-node")]
use gents_loop::account_usage::UsageSource;
use gents_loop::provider::http::{
    self as http_client, HeaderMap, Request, Response, StreamingResponse, Transport,
};
use gents_loop::provider_limit::ProviderLimitHeaders;
use net::http::Client as HttpClient;
use net::http::StatusCode;

#[cfg(feature = "embedded-node")]
use crate::usage_observation::UsageReporter;

/// The `net::http` transport every provider client ends in. A refused response
/// keeps its rate-limit headers, annotated onto the error for
/// `gents_loop::provider_limit`.
#[derive(Clone, Debug)]
pub struct ProviderHttpClient {
    inner: HttpClient,
    #[cfg(feature = "embedded-node")]
    usage: Option<Arc<UsageReporter>>,
}

impl Default for ProviderHttpClient {
    fn default() -> Self {
        Self::new(HttpClient::new(
            gents_protocol::graphql::process_edge().expect("network edge"),
        ))
    }
}

/// External premise: local model servers close a kept-alive connection once it
/// has been idle for 5 s (uvicorn's `timeout_keep_alive`, which vLLM serves
/// under; cpp-httplib's keep-alive timeout in llama.cpp's server). A request
/// written onto a connection as the server closes it is dropped unanswered,
/// and since the server may have read it, the transport never sends it again:
/// hyper resends only a request it had not begun to write on a reused
/// connection. Dropping connections idle for less than that makes a call after
/// a pause open a fresh one; hosted providers keep connections longer, and a
/// fresh connection costs them one handshake.
#[cfg(feature = "provider-clients")]
const POOL_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

impl ProviderHttpClient {
    /// Credentials are scoped to their configured provider destination.
    #[cfg(feature = "provider-clients")]
    pub(crate) fn credential_client_builder() -> net::Result<net::http::ClientBuilder> {
        Ok(gents_protocol::graphql::http_client_builder()?
            .no_redirect()
            .pool_idle_timeout(Some(POOL_IDLE_TIMEOUT)))
    }

    #[cfg(feature = "provider-clients")]
    pub(crate) fn credential_client() -> net::Result<HttpClient> {
        Self::credential_client_builder()?.build()
    }

    #[cfg(all(test, feature = "provider-clients"))]
    fn credential_client_with_idle_timeout(
        idle_timeout: std::time::Duration,
    ) -> net::Result<HttpClient> {
        Self::credential_client_builder()?
            .pool_idle_timeout(Some(idle_timeout))
            .build()
    }

    pub fn new(inner: HttpClient) -> Self {
        Self {
            inner,
            #[cfg(feature = "embedded-node")]
            usage: None,
        }
    }

    #[cfg(feature = "embedded-node")]
    pub(crate) fn with_usage(inner: HttpClient, reporter: Arc<UsageReporter>) -> Self {
        Self {
            inner,
            usage: Some(reporter),
        }
    }
}

/// Formats a `net::Error` without interpolating its URL (which may carry a
/// provider key in its query string) while keeping the underlying transport
/// cause on `source()`.
struct RedactedNetError(net::Error);

impl std::fmt::Debug for RedactedNetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for RedactedNetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.http() {
            Some(net::http::Error::Builder(_)) => f.write_str("invalid HTTP request"),
            Some(net::http::Error::Form(source)) => write!(f, "invalid HTTP form body: {source}"),
            Some(net::http::Error::Connect { source, .. }) => {
                write!(f, "cannot connect: {source}")
            }
            Some(net::http::Error::Timeout { .. }) => f.write_str("the request timed out"),
            Some(net::http::Error::Request { source, .. }) => {
                write!(f, "the request failed: {source}")
            }
            Some(net::http::Error::Status { status, .. }) => write!(f, "HTTP status {status}"),
            Some(net::http::Error::Body { source, .. }) => {
                write!(f, "reading the response failed: {source}")
            }
            Some(net::http::Error::Decode { source, .. }) => {
                write!(f, "decoding the response failed: {source}")
            }
            Some(net::http::Error::TooManyRedirects { limit, .. }) => {
                write!(f, "redirected more than {limit} times")
            }
            _ => f.write_str("network request failed"),
        }
    }
}

impl std::error::Error for RedactedNetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self.0.http() {
            Some(http) => http.source(),
            None => self.0.source(),
        }
    }
}

fn instance_error(error: net::Error) -> http_client::Error {
    http_client::Error::Instance(Box::new(RedactedNetError(error)))
}

#[cfg(feature = "embedded-node")]
pub(crate) fn observe(
    usage: &Option<Arc<UsageReporter>>,
    headers: &HeaderMap,
    source: UsageSource,
) {
    if let Some(usage) = usage {
        usage.observe(headers, source);
    }
}

pub(crate) fn rejected_response_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
) -> http_client::Error {
    let annotated = ProviderLimitHeaders::from_headers(
        headers
            .iter()
            .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?))),
        Utc::now(),
    )
    .annotate(body);
    http_client::Error::InvalidStatusCodeWithMessage(status, annotated)
}

impl Transport for ProviderHttpClient {
    fn send_streaming(
        &self,
        _call: &gents_loop::provider_call::ProviderCall,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send {
        let (parts, body) = req.into_parts();
        let request = self
            .inner
            .request(parts.method, parts.uri.to_string())
            .headers(parts.headers)
            .body(body);
        #[cfg(feature = "embedded-node")]
        let usage = self.usage.clone();
        async move {
            let response = request.send().await.map_err(instance_error)?;
            let status = response.status();
            if !status.is_success() {
                let headers = response.headers().clone();
                #[cfg(feature = "embedded-node")]
                observe(&usage, &headers, UsageSource::Error);
                let body = response.text().await.unwrap_or_default();
                return Err(rejected_response_error(status, &headers, &body));
            }
            #[cfg(feature = "embedded-node")]
            observe(&usage, response.headers(), UsageSource::Header);
            let mut builder = Response::builder()
                .status(status)
                .version(response.version());
            if let Some(headers) = builder.headers_mut() {
                *headers = response.headers().clone();
            }
            use futures::StreamExt;
            let stream: http_client::BoxedStream = Box::pin(
                response
                    .bytes_stream()
                    .map(|chunk| chunk.map_err(instance_error)),
            );
            builder.body(stream).map_err(http_client::Error::Protocol)
        }
    }
}

#[cfg(all(test, feature = "provider-clients"))]
mod profile_timeout_tests;

#[cfg(test)]
#[path = "provider_http/tests.rs"]
pub(crate) mod tests;
