use serde::de::DeserializeOwned;
use serde::Serialize;

use super::{ConfigClientError, GraphqlEndpoint};

#[derive(Debug, thiserror::Error)]
pub enum RuntimeRouteError {
    #[error("runtime endpoint is invalid")]
    InvalidEndpoint(#[source] <url::Url as std::str::FromStr>::Err),
    #[error("runtime endpoint must be an HTTP URL without credentials")]
    UnsafeEndpoint,
    #[error("runtime endpoint has no GraphQL path")]
    MissingGraphqlPath,
    #[error(fmt = gents_protocol::error_chain::held)]
    Authorization(#[source] ConfigClientError),
    #[error("runtime request failed")]
    Request(#[from] net::Error),
    #[error("runtime rejected the request ({status}): {message}")]
    Rejected {
        status: net::http::StatusCode,
        message: String,
    },
    #[error("runtime response exceeds limit")]
    ResponseTooLarge,
    #[error("invalid runtime response")]
    InvalidResponse(#[source] serde_json::Error),
}

pub fn is_runtime_route_error(error: &(dyn std::error::Error + 'static)) -> bool {
    gents_protocol::error_chain::find_map_source(error, |cause| {
        cause.downcast_ref::<RuntimeRouteError>()
    })
    .is_some()
}

pub async fn post_runtime_json<B, T>(
    endpoint: &GraphqlEndpoint,
    route: &str,
    body: &B,
    limit: usize,
) -> Result<T, RuntimeRouteError>
where
    B: Serialize,
    T: DeserializeOwned,
{
    let mut url = url::Url::parse(endpoint.url()).map_err(RuntimeRouteError::InvalidEndpoint)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(RuntimeRouteError::UnsafeEndpoint);
    }
    let base = url
        .path()
        .strip_suffix("/api/v0/graphql")
        .ok_or(RuntimeRouteError::MissingGraphqlPath)?;
    url.set_path(&format!("{base}{route}"));
    let client = gents_protocol::graphql::store_http_client_builder()?
        .no_redirect()
        .build()?;
    let mut response = endpoint
        .send_resolving(|endpoint| endpoint.authorize(client.post(url.clone()).json(body)))
        .await
        .map_err(RuntimeRouteError::Authorization)??;
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(RuntimeRouteError::ResponseTooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - bytes.len() {
            return Err(RuntimeRouteError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let message = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                let raw = String::from_utf8_lossy(&bytes);
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    status
                        .canonical_reason()
                        .unwrap_or("request failed")
                        .to_owned()
                } else {
                    trimmed.chars().take(4096).collect()
                }
            });
        return Err(RuntimeRouteError::Rejected { status, message });
    }
    serde_json::from_slice(&bytes).map_err(RuntimeRouteError::InvalidResponse)
}
