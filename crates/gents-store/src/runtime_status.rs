use std::time::Duration;

use crate::config_client::GraphqlEndpoint;
use anyhow::{Context, Result};
use gents_protocol::request_input::{RequestInput, STATUS_INPUT_CONTRACT_FIELD};
use serde::Deserialize;
use serde_json::Value;

/// The recorded runtime endpoint may be stale or unresponsive.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn runtime_http_client() -> Result<&'static net::http::Client> {
    static CLIENT: nuclei::sync::OnceCell<net::http::Client> = nuclei::sync::OnceCell::const_new();
    CLIENT
        .get_or_try_init(|| async {
            nuclei::task::spawn_blocking(|| {
                gents_protocol::graphql::http_client_builder().and_then(|builder| {
                    builder
                        .pool_idle_timeout(Some(
                            gents_protocol::graphql::POOLED_CONNECTION_IDLE_LIMIT,
                        ))
                        .timeout(HTTP_TIMEOUT)
                        .no_redirect()
                        .build()
                })
            })
            .await
            .map_err(anyhow::Error::from)
        })
        .await
}

pub async fn http_get_json<T>(client: &net::http::Client, url: &str) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    let response = client.get(url).send().await.map_err(|error| {
        let message = if error.is_connect() {
            format!(
                "no gents server found at {url}. Start one first with \
                 `gents runtime server`. Remote runtimes must be added \
                 through authenticated status enrollment in the desktop app."
            )
        } else {
            format!("sending GET request to {url}")
        };
        crate::client_error::BridgeError::runtime_http_error(error, message)
    })?;
    let status = response.status();
    let body = response.bytes().await.map_err(|error| {
        crate::client_error::BridgeError::runtime_http_error(
            error,
            format!("reading GET response body from {url}"),
        )
    })?;
    if !status.is_success() {
        anyhow::bail!(
            "GET {url} failed with {status}: {}",
            String::from_utf8_lossy(&body)
        );
    }
    serde_json::from_slice(&body).with_context(|| format!("decoding JSON response from {url}"))
}

fn has_http_scheme(endpoint: &str) -> bool {
    endpoint.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

pub fn runtime_status_url(server_address: &str) -> Result<String> {
    let trimmed = server_address.trim();
    if trimmed.is_empty() {
        anyhow::bail!("server_address is required");
    }

    let with_scheme = if has_http_scheme(trimmed) {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let mut url = url::Url::parse(&with_scheme)
        .map_err(|error| anyhow::anyhow!("server_address is not a valid URL: {error}"))?;
    let path = url.path().trim_end_matches('/');
    if let Some(prefix) = path.strip_suffix("/api/v0/graphql") {
        url.set_path(&format!("{prefix}/status"));
    } else if path.is_empty() || path == "/" || path == "/api/v0" {
        url.set_path("/status");
    } else if !path.ends_with("/status") {
        url.set_path(&format!("{path}/status"));
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

pub fn runtime_graphql_url(endpoint: &str) -> Result<String> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        anyhow::bail!("graphql endpoint is required");
    }

    let with_scheme = if has_http_scheme(trimmed) {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let mut url = url::Url::parse(&with_scheme)
        .map_err(|error| anyhow::anyhow!("graphql endpoint is not a valid URL: {error}"))?;
    let path = url.path().trim_end_matches('/').to_string();
    if !path.ends_with("/graphql") {
        anyhow::bail!("expected GraphQL endpoint ending in /graphql, got {endpoint}");
    }
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

pub fn graphql_endpoint_for_desktop_access(status_url: &str) -> Option<String> {
    let mut url = url::Url::parse(status_url).ok()?;
    let base = url.path().strip_suffix("/status")?;
    url.set_path(&format!("{base}/api/v0/graphql"));
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

pub fn normalize_runtime_connection_payload(mut payload: Value, status_url: &str) -> Value {
    if let Some(graphql) = graphql_endpoint_for_desktop_access(status_url) {
        if let Some(object) = payload.as_object_mut() {
            object.insert("graphql".into(), Value::String(graphql));
        }
    }
    payload
}

pub async fn fetch_runtime_connection_payload(endpoint: &str) -> Result<Value> {
    let client = runtime_http_client()
        .await
        .context("building runtime discovery HTTP client")?;
    fetch_runtime_connection_payload_with_client(client, endpoint).await
}

pub async fn fetch_runtime_connection_payload_with_client(
    client: &net::http::Client,
    endpoint: &str,
) -> Result<Value> {
    let status_url = runtime_status_url(endpoint)?;
    let payload: Value = http_get_json(client, &status_url).await?;
    Ok(normalize_runtime_connection_payload(payload, &status_url))
}

/// The refusal of files that `runtime` cannot take, as the person reads it: at
/// a live send, and while a saved send waits for that runtime.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{runtime} runs an older version of Gents that cannot take files from this app. Update Gents there, then retry.")]
pub struct FilesRefused {
    pub runtime: String,
}

/// Whether the runtime takes a request with files, by the version in its public
/// status. An error is no answer, not an old runtime.
pub async fn takes_files(endpoint: &GraphqlEndpoint, node_did: &str) -> Result<bool> {
    let client = endpoint.no_redirect_http_client().await?;
    let status: Value = http_get_json(client, &runtime_status_url(endpoint.url())?).await?;
    anyhow::ensure!(
        status.get("node_did").and_then(Value::as_str) == Some(node_did),
        "runtime status belongs to a different node"
    );
    let version = status
        .get(STATUS_INPUT_CONTRACT_FIELD)
        .and_then(Value::as_u64);
    let with_a_file = RequestInput {
        attachments: vec![()],
        ..Default::default()
    };
    Ok(with_a_file.captured_input_compatible(version))
}
