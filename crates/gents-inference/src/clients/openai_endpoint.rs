//! The destination, credential and transport shared by the clients of the
//! OpenAI-family wires.

use bytes::Bytes;
use gents_loop::provider::error::CompletionError;
use gents_loop::provider::exchange::event_stream;
use gents_loop::provider::http::{HeaderMap, HeaderValue, Request, Transport, Uri};
use gents_loop::provider::sse::EventDecoder;
use gents_loop::provider::streaming::ModelStream;
use gents_loop::provider_call::ProviderCall;
use net::http::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;

/// Why a client has no endpoint. A base URL can carry a credential in its
/// user info or query, so no variant repeats any of its text.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EndpointError {
    #[error("the provider base URL is not an absolute URI")]
    BaseUrl,
    #[error("the provider API key is not a legal header value")]
    ApiKey,
}

#[derive(Clone)]
pub struct OpenAiEndpoint<T> {
    transport: T,
    uri: Uri,
    headers: HeaderMap,
}

impl<T> OpenAiEndpoint<T>
where
    T: Transport + Clone + 'static,
{
    /// The endpoint at `path` under `base_url`, whose query, if any, is kept.
    /// `headers` go on every request; a credential they already carry is
    /// kept, otherwise `api_key` is sent as the bearer.
    pub fn new(
        api_key: &str,
        base_url: &str,
        path: &str,
        transport: T,
        mut headers: HeaderMap,
    ) -> Result<Self, EndpointError> {
        if !headers.contains_key(AUTHORIZATION) {
            let mut bearer = HeaderValue::from_str(&format!("Bearer {api_key}"))
                .map_err(|_| EndpointError::ApiKey)?;
            bearer.set_sensitive(true);
            headers.insert(AUTHORIZATION, bearer);
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(Self {
            transport,
            uri: endpoint_uri(base_url, path).ok_or(EndpointError::BaseUrl)?,
            headers,
        })
    }

    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    fn request<E>(&self, body: Result<Value, E>) -> Result<Request<Bytes>, CompletionError>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        let body = body.map_err(|error| CompletionError::RequestError(Box::new(error)))?;
        let mut request = Request::post(self.uri.clone())
            .body(Bytes::from(serde_json::to_vec(&body)?))
            .map_err(gents_loop::provider::http::Error::from)?;
        *request.headers_mut() = self.headers.clone();
        Ok(request)
    }

    pub(crate) fn events<D, E>(
        &self,
        call: &ProviderCall,
        body: Result<Value, E>,
        decoder: D,
    ) -> Result<ModelStream, CompletionError>
    where
        D: EventDecoder,
        E: std::error::Error + Send + Sync + 'static,
    {
        Ok(event_stream(
            self.transport.clone(),
            call.clone(),
            self.request(body)?,
            decoder,
        ))
    }
}

/// A configured base URL without the slashes ending its path. A URL with a
/// query is left whole: its path is trimmed where it is parsed, and a slash
/// ending a query value is part of that value.
pub(crate) fn trimmed_base_url(base_url: &str) -> &str {
    let base_url = base_url.trim();
    if base_url.contains('?') {
        base_url
    } else {
        base_url.trim_end_matches('/')
    }
}

fn endpoint_uri(base_url: &str, path: &str) -> Option<Uri> {
    let mut parts = base_url.trim().parse::<Uri>().ok()?.into_parts();
    parts.scheme.as_ref()?;
    parts.authority.as_ref()?;
    let base = parts.path_and_query.take();
    let (base_path, query) = base
        .as_ref()
        .map_or(("", None), |base| (base.path(), base.query()));
    let mut joined = format!(
        "{}/{}",
        base_path.trim_end_matches('/'),
        path.trim_start_matches('/')
    );
    if let Some(query) = query {
        joined.push('?');
        joined.push_str(query);
    }
    parts.path_and_query = Some(joined.parse().ok()?);
    Uri::from_parts(parts).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clients::provider_http::ProviderHttpClient;

    fn endpoint(base_url: &str) -> Result<String, EndpointError> {
        OpenAiEndpoint::new(
            "key",
            base_url,
            "/chat/completions",
            ProviderHttpClient::default(),
            HeaderMap::new(),
        )
        .map(|endpoint| endpoint.uri().to_string())
    }

    #[test]
    fn the_path_joins_the_base_without_doubling_slashes_or_losing_its_query() {
        for (base, expected) in [
            (
                "https://api.test/v1",
                "https://api.test/v1/chat/completions",
            ),
            (
                "https://api.test/v1/",
                "https://api.test/v1/chat/completions",
            ),
            ("https://api.test", "https://api.test/chat/completions"),
            (
                "https://api.test/openai/v1?api-version=2025-01-01",
                "https://api.test/openai/v1/chat/completions?api-version=2025-01-01",
            ),
        ] {
            assert_eq!(endpoint(base).as_deref(), Ok(expected), "{base}");
        }
    }

    #[test]
    fn a_normalized_oauth_endpoint_keeps_a_query_value_ending_in_a_slash() {
        use crate::clients::{chatgpt_codex, xai_grok};
        for normalize in [
            chatgpt_codex::normalize_endpoint,
            xai_grok::normalize_endpoint,
        ] {
            assert_eq!(normalize(" https://api.test/v1// "), "https://api.test/v1");
            let normalized = normalize("https://api.test/v1/?token=abc/");
            assert_eq!(normalized, "https://api.test/v1/?token=abc/");
            assert_eq!(
                endpoint(&normalized).as_deref(),
                Ok("https://api.test/v1/chat/completions?token=abc/")
            );
        }
        assert_eq!(
            chatgpt_codex::normalize_endpoint(" / "),
            chatgpt_codex::default_backend_endpoint()
        );
        assert_eq!(
            xai_grok::normalize_endpoint(""),
            xai_grok::default_backend_endpoint()
        );
    }

    #[test]
    fn a_refused_base_url_is_reported_without_its_text() {
        for base in [
            "",
            "api.test/v1",
            "/v1?key=sk-secret",
            "https://user:sk secret@api.test",
        ] {
            let error = endpoint(base).unwrap_err();
            assert_eq!(error, EndpointError::BaseUrl, "{base}");
            assert!(!error.to_string().contains("secret"));
        }
        let error = OpenAiEndpoint::new(
            "sk-secret\n",
            "https://api.test",
            "/responses",
            ProviderHttpClient::default(),
            HeaderMap::new(),
        )
        .map(|_| ())
        .unwrap_err();
        assert_eq!(error, EndpointError::ApiKey);
        assert!(!error.to_string().contains("secret"));
    }
}
