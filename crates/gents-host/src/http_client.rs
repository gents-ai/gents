use anyhow::{Context, Result};
use serde::de::DeserializeOwned;

pub async fn http_get_json<T>(request: net::http::RequestBuilder) -> Result<T>
where
    T: DeserializeOwned,
{
    let (url, body) = http_send_bytes(request).await?;
    serde_json::from_slice(&body).with_context(|| format!("decoding JSON response from {url}"))
}

pub async fn http_send(request: net::http::RequestBuilder) -> Result<()> {
    http_send_bytes(request).await.map(|_| ())
}

async fn http_send_bytes(request: net::http::RequestBuilder) -> Result<(url::Url, Vec<u8>)> {
    let response = request.send().await.context("sending HTTP request")?;
    successful_body(response).await
}

pub type EndpointRequestBuilder<'a> = &'a (dyn Fn(
    &gents_store::config_client::GraphqlEndpoint,
) -> Result<net::http::RequestBuilder, gents_store::config_client::ConfigClientError>
         + Sync);

/// [`http_get_json`] for the request `build` makes on `endpoint`, sent again
/// once when its credential is refused and the home's status recovers it.
pub async fn endpoint_get_json<T>(
    endpoint: &gents_store::config_client::GraphqlEndpoint,
    build: EndpointRequestBuilder<'_>,
) -> Result<T>
where
    T: DeserializeOwned,
{
    let (url, body) = endpoint_send_bytes(endpoint, build).await?;
    serde_json::from_slice(&body).with_context(|| format!("decoding JSON response from {url}"))
}

/// [`http_send`] for the request `build` makes on `endpoint`, as
/// [`endpoint_get_json`] sends it.
pub async fn endpoint_send(
    endpoint: &gents_store::config_client::GraphqlEndpoint,
    build: EndpointRequestBuilder<'_>,
) -> Result<()> {
    endpoint_send_bytes(endpoint, build).await.map(|_| ())
}

async fn endpoint_send_bytes(
    endpoint: &gents_store::config_client::GraphqlEndpoint,
    build: EndpointRequestBuilder<'_>,
) -> Result<(url::Url, Vec<u8>)> {
    let response = endpoint.send_resolving(build).await?.map_err(|error| {
        let target = match gents_protocol::graphql::http_error_url(&error) {
            Some(url) => url.to_string(),
            None => endpoint.url().to_owned(),
        };
        anyhow::Error::new(error).context(format!("sending a request to {target}"))
    })?;
    successful_body(response).await
}

async fn successful_body(response: net::http::Response) -> Result<(url::Url, Vec<u8>)> {
    let url = response.url().clone();
    let status = response.status();
    let body = response
        .bytes()
        .await
        .with_context(|| format!("reading the response body from {url}"))?;
    if !status.is_success() {
        anyhow::bail!(
            "{url} failed with {status}: {}",
            String::from_utf8_lossy(&body)
        );
    }
    Ok((url, body.to_vec()))
}

pub fn normalize_optional_string(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gents_store::config_client::GraphqlEndpoint;
    use nuclei::net::TcpListener;

    use super::{endpoint_get_json, endpoint_send};

    fn local_url(addr: std::net::SocketAddr, path: &str) -> String {
        format!("http://{addr}{path}")
    }

    #[nuclei::test]
    async fn endpoint_send_reports_actual_request_url_on_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let graphql = GraphqlEndpoint::anonymous(local_url(addr, "/api/v0/graphql"));
        let connect_url = local_url(addr, "/api/v0/p2p/connect");
        let client = gents_protocol::graphql::http_client_builder()
            .unwrap()
            .no_proxy()
            .build()
            .unwrap();

        let error = endpoint_send(&graphql, &|endpoint| {
            endpoint.authorize(
                client
                    .post(&connect_url)
                    .timeout(Duration::from_millis(100))
                    .json(&vec!["/ip4/127.0.0.1/udp/19201/pinc/peer-z"]),
            )
        })
        .await
        .expect_err("stalled listener must time out");

        let outer = error.to_string();
        assert!(
            outer.contains(&connect_url),
            "expected outer error context to reference {connect_url}, got: {outer}"
        );
        assert!(
            !outer.contains("/api/v0/graphql"),
            "outer error context must not claim /api/v0/graphql: {outer}"
        );
        let source = gents_protocol::error_chain::find_source::<net::Error>(error.as_ref())
            .expect("transport error must remain downcastable");
        assert!(
            source.is_timeout(),
            "expected timeout error, got: {error:#}"
        );
    }

    #[nuclei::test]
    async fn endpoint_get_json_reports_actual_request_url_on_connect_error() {
        let unreachable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = unreachable.local_addr().unwrap();
        drop(unreachable);
        let graphql = GraphqlEndpoint::anonymous(local_url(addr, "/api/v0/graphql"));
        let info_url = local_url(addr, "/api/v0/p2p/info");
        let client = gents_protocol::graphql::http_client_builder()
            .unwrap()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();

        let error = endpoint_get_json::<serde_json::Value>(&graphql, &|endpoint| {
            endpoint.authorize(client.get(&info_url))
        })
        .await
        .expect_err("closed listener must fail to connect");

        let outer = error.to_string();
        assert!(
            outer.contains(&info_url),
            "expected outer error context to reference {info_url}, got: {outer}"
        );
        assert!(
            !outer.contains("/api/v0/graphql"),
            "outer error context must not claim /api/v0/graphql: {outer}"
        );
    }
}
