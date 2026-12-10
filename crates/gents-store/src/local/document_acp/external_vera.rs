use std::cmp::Ordering;
use std::fmt;
use std::time::Duration;

use rapidhash::RapidHashSet;
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::Deserialize;

use super::DocumentAcpError;

#[cfg(test)]
mod tests;

pub const CONSENSUS_KEY_BYTES: usize = 96;
pub const DEFAULT_RPC_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
pub const MAX_NODE_STATUS_RESPONSE_BYTES: usize = 64 * 1024;

/// Subset of `vera_nodeStatus` telemetry used to select a healthy validator endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VeraNodeStatus {
    pub chain_id: u64,
    #[serde(default)]
    pub finalized_height: Option<u64>,
    #[serde(default)]
    pub head_height: Option<u64>,
    #[serde(default)]
    pub backfilling: bool,
}

/// Healthy external Vera RPC endpoint chosen by [`select_healthy_rpc_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedRpcEndpoint {
    pub url: String,
    pub status: VeraNodeStatus,
}

#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    jsonrpc: String,
    id: serde_json::Value,
    #[serde(default)]
    result: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

/// Validate a single external Vera JSON-RPC URL (`http://` or `https://`).
pub fn parse_rpc_url(raw: &str) -> Result<String, DocumentAcpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DocumentAcpError::InvalidRpcUrl {
            url: raw.to_owned(),
            reason: "URL must not be empty".to_owned(),
        });
    }
    let parsed = url::Url::parse(trimmed).map_err(|error| DocumentAcpError::InvalidRpcUrl {
        url: raw.to_owned(),
        reason: error.to_string(),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(DocumentAcpError::InvalidRpcUrl {
            url: raw.to_owned(),
            reason: format!(
                "unsupported scheme {:?}; expected \"http\" or \"https\"",
                parsed.scheme()
            ),
        });
    }
    if !parsed.has_host() {
        return Err(DocumentAcpError::InvalidRpcUrl {
            url: raw.to_owned(),
            reason: "URL must include a host".to_owned(),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DocumentAcpError::InvalidRpcUrl {
            url: raw.to_owned(),
            reason: "URL must not embed credentials".to_owned(),
        });
    }
    if parsed.query().is_some() {
        return Err(DocumentAcpError::InvalidRpcUrl {
            url: raw.to_owned(),
            reason: "URL must not include a query string".to_owned(),
        });
    }
    if parsed.fragment().is_some() {
        return Err(DocumentAcpError::InvalidRpcUrl {
            url: raw.to_owned(),
            reason: "URL must not include a fragment".to_owned(),
        });
    }
    // Canonicalize scheme and host to lowercase so downstream `derive_ws_url`
    // and deduplication behave identically across equivalent URL spellings.
    let canonical = parsed.as_str();
    let canonical = if parsed.path() == "/" {
        canonical.strip_suffix('/').unwrap_or(canonical)
    } else {
        canonical
    };
    Ok(canonical.to_owned())
}

/// Validate and deduplicate external Vera RPC URLs, preserving caller order.
pub fn normalize_rpc_urls<I, S>(urls: I) -> Result<Vec<String>, DocumentAcpError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = RapidHashSet::default();
    let mut normalized = Vec::new();
    for raw in urls {
        let url = parse_rpc_url(raw.as_ref())?;
        if seen.insert(url.clone()) {
            normalized.push(url);
        }
    }
    if normalized.is_empty() {
        return Err(DocumentAcpError::EmptyRpcUrls);
    }
    Ok(normalized)
}

pub fn validate_chain_id(chain_id: u64) -> Result<(), DocumentAcpError> {
    if chain_id == 0 {
        return Err(DocumentAcpError::InvalidClusterTrust {
            reason: "chain_id must be greater than 0".to_owned(),
        });
    }
    Ok(())
}

/// Validate a hex-encoded 96-byte BLS12-381 G2 consensus public key and return
/// its canonical lowercase hex encoding without a `0x` prefix.
pub fn validate_consensus_key(raw: &str) -> Result<String, DocumentAcpError> {
    let trimmed = raw.trim();
    let hex_body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex_body.is_empty() {
        return Err(DocumentAcpError::InvalidClusterTrust {
            reason: "consensus_key must not be empty; expected 96-byte (192 hex chars) BLS12-381 G2 public key".to_owned(),
        });
    }
    let bytes = hex::decode(hex_body).map_err(|error| DocumentAcpError::InvalidClusterTrust {
        reason: format!(
            "consensus_key must be valid hex encoding a 96-byte BLS12-381 G2 public key: {error}"
        ),
    })?;
    if bytes.len() != CONSENSUS_KEY_BYTES {
        return Err(DocumentAcpError::InvalidClusterTrust {
            reason: format!(
                "consensus_key must be {CONSENSUS_KEY_BYTES} bytes ({} hex chars) for BLS12-381 G2, got {} bytes",
                CONSENSUS_KEY_BYTES * 2,
                bytes.len()
            ),
        });
    }
    if bytes.iter().all(|&byte| byte == 0) {
        return Err(DocumentAcpError::InvalidClusterTrust {
            reason: "consensus_key must not be all zeros".to_owned(),
        });
    }
    Ok(hex::encode(bytes))
}

/// Deserialize either a legacy single `"rpc_url": "http://..."` string or a
/// list `"rpc_urls": ["http://...", ...]`.
pub(super) fn deserialize_rpc_urls<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct RpcUrlsVisitor;

    impl<'de> Visitor<'de> for RpcUrlsVisitor {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a Vera RPC URL string or a non-empty list of Vera RPC URLs")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(vec![value.to_owned()])
        }

        fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(vec![value])
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut urls = Vec::new();
            while let Some(url) = seq.next_element::<String>()? {
                urls.push(url);
            }
            if urls.is_empty() {
                return Err(de::Error::custom(
                    "rpc_urls must contain at least one Vera RPC URL",
                ));
            }
            Ok(urls)
        }
    }

    deserializer.deserialize_any(RpcUrlsVisitor)
}

/// Probe all configured external Vera validator JSON-RPC endpoints concurrently
/// via `vera_nodeStatus` and pick the healthiest endpoint matching `expected_chain_id`.
pub async fn select_healthy_rpc_url(
    urls: &[String],
    expected_chain_id: u64,
) -> Result<SelectedRpcEndpoint, DocumentAcpError> {
    select_healthy_rpc_url_with_timeout(urls, expected_chain_id, DEFAULT_RPC_PROBE_TIMEOUT).await
}

pub async fn select_healthy_rpc_url_with_timeout(
    urls: &[String],
    expected_chain_id: u64,
    timeout: Duration,
) -> Result<SelectedRpcEndpoint, DocumentAcpError> {
    let urls = normalize_rpc_urls(urls)?;
    let client = gents_protocol::graphql::http_client_builder()
        .and_then(|builder| {
            builder
                .timeout(timeout)
                .connect_timeout(timeout)
                .no_redirect()
                .build()
        })
        .map_err(|error| DocumentAcpError::ExternalEndpointUnavailable {
            details: format!("failed to construct HTTP client for Vera health probe: {error}"),
        })?;

    let probes = futures::future::join_all(
        urls.iter()
            .enumerate()
            .map(|(index, url)| probe_endpoint(&client, index, url, expected_chain_id)),
    )
    .await;

    let mut healthy = Vec::new();
    let mut failures = Vec::new();
    for outcome in probes {
        match outcome {
            ProbeOutcome::Healthy { index, url, status } => {
                healthy.push((index, url, status));
            }
            ProbeOutcome::Unhealthy { url, reason } => {
                tracing::warn!(rpc_url = %url, reason = %reason, "skipping unhealthy external Vera RPC endpoint");
                failures.push(format!("{url}: {reason}"));
            }
        }
    }

    let Some(best) = choose_best_candidate(healthy) else {
        return Err(DocumentAcpError::ExternalEndpointUnavailable {
            details: failures.join("; "),
        });
    };

    tracing::info!(
        rpc_url = %best.url,
        chain_id = best.status.chain_id,
        finalized_height = ?best.status.finalized_height,
        head_height = ?best.status.head_height,
        backfilling = best.status.backfilling,
        unhealthy_count = failures.len(),
        "selected external Vera RPC endpoint"
    );

    Ok(best)
}

enum ProbeOutcome {
    Healthy {
        index: usize,
        url: String,
        status: VeraNodeStatus,
    },
    Unhealthy {
        url: String,
        reason: String,
    },
}

async fn probe_endpoint(
    client: &net::http::Client,
    index: usize,
    url: &str,
    expected_chain_id: u64,
) -> ProbeOutcome {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1_u64,
        "method": "vera_nodeStatus",
        "params": [],
    });
    let response = match client.post(url).json(&request).send().await {
        Ok(response) => response,
        Err(error) => {
            return ProbeOutcome::Unhealthy {
                url: url.to_owned(),
                reason: error.to_string(),
            };
        }
    };
    let status_code = response.status();
    if !status_code.is_success() {
        return ProbeOutcome::Unhealthy {
            url: url.to_owned(),
            reason: format!("HTTP {status_code}"),
        };
    }
    let bytes = match read_bounded_body(response, MAX_NODE_STATUS_RESPONSE_BYTES).await {
        Ok(bytes) => bytes,
        Err(reason) => {
            return ProbeOutcome::Unhealthy {
                url: url.to_owned(),
                reason,
            };
        }
    };
    let rpc: JsonRpcResponse = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            return ProbeOutcome::Unhealthy {
                url: url.to_owned(),
                reason: format!("invalid JSON-RPC response: {error}"),
            };
        }
    };
    if rpc.jsonrpc != "2.0" || rpc.id.as_u64() != Some(1) {
        return ProbeOutcome::Unhealthy {
            url: url.to_owned(),
            reason: "JSON-RPC protocol version or request id mismatch".to_owned(),
        };
    }
    if let Some(error) = rpc.error {
        return ProbeOutcome::Unhealthy {
            url: url.to_owned(),
            reason: format!("JSON-RPC error {}: {}", error.code, error.message),
        };
    }
    let Some(result) = rpc.result else {
        return ProbeOutcome::Unhealthy {
            url: url.to_owned(),
            reason: "JSON-RPC response missing result".to_owned(),
        };
    };
    let node_status: VeraNodeStatus = match serde_json::from_value(result) {
        Ok(parsed) => parsed,
        Err(error) => {
            return ProbeOutcome::Unhealthy {
                url: url.to_owned(),
                reason: format!("invalid vera_nodeStatus payload: {error}"),
            };
        }
    };
    if node_status.chain_id != expected_chain_id {
        return ProbeOutcome::Unhealthy {
            url: url.to_owned(),
            reason: format!(
                "chain_id mismatch: expected {expected_chain_id}, got {}",
                node_status.chain_id
            ),
        };
    }
    ProbeOutcome::Healthy {
        index,
        url: url.to_owned(),
        status: node_status,
    }
}

async fn read_bounded_body(
    mut response: net::http::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|size| size > max_bytes as u64)
    {
        return Err(format!(
            "vera_nodeStatus response exceeds {max_bytes}-byte limit"
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("reading vera_nodeStatus response failed: {error}"))?
    {
        if chunk.len() > max_bytes - bytes.len() {
            return Err(format!(
                "vera_nodeStatus response exceeds {max_bytes}-byte limit"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn choose_best_candidate(
    mut candidates: Vec<(usize, String, VeraNodeStatus)>,
) -> Option<SelectedRpcEndpoint> {
    candidates.sort_by(|(idx_a, _, a), (idx_b, _, b)| compare_candidates(*idx_a, a, *idx_b, b));
    candidates
        .into_iter()
        .next()
        .map(|(_, url, status)| SelectedRpcEndpoint { url, status })
}

fn compare_candidates(
    idx_a: usize,
    a: &VeraNodeStatus,
    idx_b: usize,
    b: &VeraNodeStatus,
) -> Ordering {
    // Non-backfilling nodes outrank backfilling nodes.
    a.backfilling
        .cmp(&b.backfilling)
        // Higher finalized height wins; Some(_) beats None.
        .then_with(|| b.finalized_height.cmp(&a.finalized_height))
        // Higher head height breaks finalized ties.
        .then_with(|| b.head_height.cmp(&a.head_height))
        // Preserve caller-configured priority order on full ties.
        .then_with(|| idx_a.cmp(&idx_b))
}
