use std::path::Path;

use anyhow::{Context, Result};
use gents_store::runtime_status::{http_get_json, runtime_http_client, runtime_status_url};
use serde::Deserialize;

pub(super) async fn peer_status(
    record: &gents_protocol::runtime_connection::RuntimeConnection,
) -> Result<Option<serde_json::Value>> {
    let Some(url) = peer_status_url(record)? else {
        return Ok(None);
    };
    let client = runtime_http_client().await?;
    http_get_json(client, &url).await.map(Some)
}

pub(super) fn peer_status_url(
    record: &gents_protocol::runtime_connection::RuntimeConnection,
) -> Result<Option<String>> {
    runtime_status_url(&record.graphql).map(Some)
}

pub(super) fn read_json<T>(path: &Path) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("decoding {}", path.display()))
}
