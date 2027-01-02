use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use gents_p2p::operations::replication::PeerReplication;
use gents_p2p::p2p::hubs::configured_hub_count;
use gents_service::args::P2pTransportArg;
use gents_service::home_state::read_runtime_state;
use gents_service::state::StoredRuntimeState;
use gents_store::config_client::GraphqlEndpoint;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::http::router::RuntimeHttpState;
use crate::http_client::normalize_optional_string;

fn p2p_collection_names(
    collection_ids: &[String],
    collection_names_by_id: &BTreeMap<String, String>,
) -> Vec<String> {
    collection_ids
        .iter()
        .filter_map(|id| collection_names_by_id.get(id).cloned())
        .collect()
}

/// The live replicators as the runtime reports them, with the name of every
/// collection ID it can resolve.
pub async fn fetch_replicators(graphql: &GraphqlEndpoint) -> Result<Vec<P2pReplicatorOutputRow>> {
    let api_base = gents_store::config_client::graphql_api_base(graphql.url())?;
    let rows: Vec<P2pReplicatorRow> =
        get_authorized_json(graphql, &format!("{api_base}/p2p/replicators")).await?;
    let collection_names_by_id = load_collection_name_by_id(graphql, &api_base).await?;
    Ok(rows
        .into_iter()
        .map(|row| P2pReplicatorOutputRow {
            collection_names: p2p_collection_names(&row.collection_ids, &collection_names_by_id),
            filtered_collections: row
                .filters
                .into_keys()
                .map(|token| collection_names_by_id.get(&token).cloned().unwrap_or(token))
                .collect(),
            id: row.id,
            addresses: row.addresses,
            collection_ids: row.collection_ids,
        })
        .collect())
}

/// The live replicators as what this node replicates to each peer.
pub async fn fetch_peer_replications(graphql: &GraphqlEndpoint) -> Result<Vec<PeerReplication>> {
    Ok(fetch_replicators(graphql)
        .await?
        .into_iter()
        .filter_map(peer_replication)
        .collect())
}

fn peer_replication(row: P2pReplicatorOutputRow) -> Option<PeerReplication> {
    let address = row.addresses.into_iter().next();
    let peer_id = address
        .as_deref()
        .and_then(gents_p2p::p2p::peer_id_from_addr)
        .or(row.id)?;
    Some(PeerReplication::named(
        peer_id,
        address,
        row.collection_names,
        row.filtered_collections,
    ))
}

async fn load_collection_name_by_id(
    graphql: &GraphqlEndpoint,
    api_base: &str,
) -> Result<BTreeMap<String, String>> {
    Ok(get_authorized_json::<Vec<Value>>(
        graphql,
        &format!("{api_base}/collections?get_inactive=true"),
    )
    .await?
    .into_iter()
    .filter_map(|row| {
        let id = collection_version_string_field(&row, &["CollectionID", "collection_id"])?;
        let name = collection_version_string_field(&row, &["Name", "name"])?;
        Some((id, name))
    })
    .collect())
}

fn collection_version_string_field(row: &Value, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        row.get(*name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    })
}

pub fn flatten_p2p_fields(map: &mut serde_json::Map<String, Value>, p2p: &Value) {
    map.insert(
        "p2p_enabled".to_string(),
        p2p.get("enabled").cloned().unwrap_or(Value::Bool(false)),
    );
    for field in [
        "p2p_transport",
        "p2p_peer_id",
        "p2p_listen_addresses",
        "p2p_shareable_address",
        "p2p_connected_peers",
        "p2p_enrolled_peer_count",
        "p2p_replicator_count",
        "p2p_hub_count",
        "p2p_admission",
        "p2p_sync_status",
        "p2p_error",
    ] {
        map.insert(
            field.to_string(),
            p2p.get(field).cloned().unwrap_or(Value::Null),
        );
    }
}

/// `home` is the selected home whose `runtime.json` records this endpoint's
/// runtime; `None` consults no home, never the default one, because a server
/// serving one home must not read another's state.
async fn recorded_runtime_state(
    home: Option<&Path>,
    graphql: &GraphqlEndpoint,
) -> Result<Option<StoredRuntimeState>> {
    let Some(home) = home.map(Path::to_path_buf) else {
        return Ok(None);
    };
    let expected_url = graphql.url().to_owned();
    nuclei::task::spawn_blocking(move || {
        Ok(read_runtime_state(&home)?.filter(|state| state.graphql == expected_url))
    })
    .await
}

pub fn disabled_p2p_status() -> Value {
    json!({
        "enabled": false,
        "p2p_transport": P2pTransportArg::None.as_str(),
        "p2p_peer_id": Value::Null,
        "p2p_listen_addresses": [],
        "p2p_shareable_address": Value::Null,
        "p2p_connected_peers": [],
        "p2p_enrolled_peer_count": Value::Null,
        "p2p_replicator_count": 0,
        "p2p_hub_count": 0,
        "p2p_admission": Value::Null,
        "p2p_sync_status": Value::Null,
        "p2p_error": Value::Null,
    })
}

/// Authoritative server-side P2P status for `/status`, anchored to the serving
/// runtime's live node, transport and enrollment authority.
pub async fn load_runtime_http_p2p_status(
    state: &RuntimeHttpState,
    reader: &GraphqlEndpoint,
) -> Value {
    let transport_disabled = state
        .observation_node()
        .is_some_and(|node| gents_store::node_access::operations(node).is_none());
    if transport_disabled {
        let mut p2p = disabled_p2p_status();
        p2p["p2p_enrolled_peer_count"] = json!(enrolled_peer_count(state).await);
        return p2p;
    }
    let home = state.home.as_deref().map(Path::new);
    let mut p2p = match fetch_transport_p2p_status(home, reader).await {
        Ok(status) => status,
        Err(error) => persisted_p2p_error_fallback(home, reader, error).await,
    };
    let Some(map) = p2p.as_object_mut() else {
        return p2p;
    };
    if let Some(admission) = state.p2p_admission.as_ref() {
        map.insert("p2p_admission".to_string(), admission.to_json());
    }
    if map.get("p2p_error").is_some_and(|error| !error.is_null()) {
        return p2p;
    }
    if let Some(node) = state.observation_node() {
        map.insert(
            "p2p_hub_count".to_string(),
            json!(configured_hub_count(node)),
        );
        map.insert(
            "p2p_enrolled_peer_count".to_string(),
            json!(enrolled_peer_count(state).await),
        );
    }
    p2p
}

async fn enrolled_peer_count(state: &RuntimeHttpState) -> Option<usize> {
    let decisions = state.enrollment_decisions.read().await.clone()?;
    let authority = state
        .activation_runtime
        .get()
        .and_then(|runtime| runtime.enrollment_authority());
    decisions
        .enrolled_member_count(authority.as_ref())
        .await
        .inspect_err(|error| tracing::debug!(%error, "enrolled peers could not be counted"))
        .ok()
}

async fn persisted_p2p_error_fallback(
    home: Option<&Path>,
    graphql: &GraphqlEndpoint,
    error: anyhow::Error,
) -> Value {
    let runtime_state = recorded_runtime_state(home, graphql).await.ok().flatten();
    let mut status = persisted_p2p_status(runtime_state.as_ref());
    if let Some(map) = status.as_object_mut() {
        map.insert("p2p_error".to_string(), Value::String(error.to_string()));
    }
    status
}

pub async fn load_live_http_p2p_status(home: Option<&Path>, graphql: &GraphqlEndpoint) -> Value {
    match fetch_live_http_p2p_status(home, graphql).await {
        Ok(status) => status,
        Err(error) => persisted_p2p_error_fallback(home, graphql, error).await,
    }
}

async fn get_authorized_json<T>(graphql: &GraphqlEndpoint, url: &str) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    let client = p2p_http_client()?;
    crate::http_client::endpoint_get_json(graphql, &|graphql| graphql.authorize(client.get(url)))
        .await
}

/// Fetches `/api/v0/p2p/shareable-address`, returning `Ok(None)` only when the
/// live server returns HTTP 400 (`defradb.rs@9c9d52a` `PeerError::NoP2P`) along
/// with empty listen addresses.
async fn fetch_shareable_address_or_disabled(
    graphql: &GraphqlEndpoint,
    url: &str,
    listen_addresses: &[String],
) -> Result<Option<String>> {
    use crate::http::version::P2pShareableAddressResponse;
    let client = p2p_http_client()?;
    let response = graphql
        .send_resolving(|graphql| graphql.authorize(client.get(url)))
        .await?
        .with_context(|| format!("sending a request to {url}"))?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .with_context(|| format!("reading the response body from {url}"))?;
    if status == axum::http::StatusCode::BAD_REQUEST && listen_addresses.is_empty() {
        return Ok(None);
    }
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&body);
        anyhow::bail!("HTTP {status} from {url}: {}", detail.trim());
    }
    let parsed: P2pShareableAddressResponse = serde_json::from_slice(&body)
        .with_context(|| format!("decoding JSON response from {url}"))?;
    let address = normalize_optional_string(parsed.address.as_deref())
        .context("runtime reported an empty shareable P2P address")?;
    Ok(Some(address))
}

pub async fn fetch_live_http_p2p_status(
    home: Option<&Path>,
    graphql: &GraphqlEndpoint,
) -> Result<Value> {
    if let Ok(status_url) = crate::readiness::runtime_status_url(graphql) {
        if let Ok(status) = get_authorized_json::<Value>(graphql, &status_url).await {
            if let Some(p2p) = status.get("p2p").filter(|value| {
                value.is_object()
                    && value.get("enabled").is_some()
                    && value.get("p2p_error").is_none_or(|error| error.is_null())
            }) {
                return Ok(p2p.clone());
            }
        }
    }
    fetch_transport_p2p_status(home, graphql).await
}

pub(crate) async fn fetch_transport_p2p_status(
    home: Option<&Path>,
    graphql: &GraphqlEndpoint,
) -> Result<Value> {
    use crate::http::version::NodeIdentityResponse;
    let runtime_state = recorded_runtime_state(home, graphql).await?;
    let api_base = gents_store::config_client::graphql_api_base(graphql.url())?;
    let listen_addresses: Vec<String> =
        get_authorized_json(graphql, &format!("{api_base}/p2p/info")).await?;
    let Some(shareable_address) = fetch_shareable_address_or_disabled(
        graphql,
        &format!("{api_base}/p2p/shareable-address"),
        &listen_addresses,
    )
    .await?
    else {
        return Ok(disabled_p2p_status());
    };
    let identity =
        get_authorized_json::<NodeIdentityResponse>(graphql, &format!("{api_base}/node/identity"))
            .await
            .ok();
    let transport = runtime_state
        .as_ref()
        .map(|state| state.p2p_transport.as_str())
        .filter(|transport| !transport.is_empty() && *transport != P2pTransportArg::None.as_str())
        .unwrap_or(P2pTransportArg::Pinc.as_str());
    let peer_id = resolve_p2p_peer_id(
        identity
            .as_ref()
            .and_then(|identity| identity.peer_id.as_deref()),
        Some(&shareable_address),
        &listen_addresses,
        runtime_state
            .as_ref()
            .and_then(|state| state.p2p_peer_id.as_deref()),
    )
    .context("runtime reported a shareable P2P address but no usable peer id")?;
    let connected_peers: Vec<String> =
        get_authorized_json(graphql, &format!("{api_base}/p2p/active-peers")).await?;
    let replicator_count =
        get_authorized_json::<Vec<Value>>(graphql, &format!("{api_base}/p2p/replicators"))
            .await
            .ok()
            .map(|rows| rows.len());
    let hub_count = runtime_state.as_ref().map(|state| state.p2p_hub_count);
    let sync_status = get_authorized_json::<Value>(graphql, &format!("{api_base}/p2p/sync/status"))
        .await
        .unwrap_or(Value::Null);
    let p2p_admission = runtime_state
        .as_ref()
        .and_then(|state| state.p2p_admission.as_ref())
        .map(|admission| admission.to_json())
        .unwrap_or(Value::Null);
    Ok(json!({
        "enabled": true,
        "p2p_transport": transport,
        "p2p_peer_id": peer_id,
        "p2p_listen_addresses": listen_addresses,
        "p2p_shareable_address": shareable_address,
        "p2p_connected_peers": connected_peers,
        "p2p_enrolled_peer_count": Value::Null,
        "p2p_replicator_count": replicator_count,
        "p2p_hub_count": hub_count,
        "p2p_admission": p2p_admission,
        "p2p_sync_status": sync_status,
        "p2p_error": Value::Null,
    }))
}

pub async fn fetch_connected_peer_ids(graphql: &GraphqlEndpoint) -> Result<Vec<String>> {
    let api_base = gents_store::config_client::graphql_api_base(graphql.url())?;
    get_authorized_json(graphql, &format!("{api_base}/p2p/active-peers")).await
}

/// Persisted P2P configuration fallback when no live probe succeeded or when
/// diagnosing a stopped runtime. Never fabricates live counts.
pub fn persisted_p2p_status(runtime_state: Option<&StoredRuntimeState>) -> Value {
    match runtime_state {
        Some(runtime_state) => {
            let enabled = runtime_state.p2p_transport != P2pTransportArg::None.as_str();
            let live_count = if enabled { Value::Null } else { json!(0) };
            json!({
                "enabled": enabled,
                "p2p_transport": runtime_state.p2p_transport,
                "p2p_peer_id": runtime_state.p2p_peer_id,
                "p2p_listen_addresses": runtime_state.p2p_listen_addresses,
                "p2p_shareable_address": Value::Null,
                "p2p_connected_peers": [],
                "p2p_enrolled_peer_count": Value::Null,
                "p2p_replicator_count": live_count,
                "p2p_hub_count": runtime_state.p2p_hub_count,
                "p2p_admission": runtime_state
                    .p2p_admission
                    .as_ref()
                    .map(|admission| admission.to_json())
                    .unwrap_or(Value::Null),
                "p2p_sync_status": Value::Null,
                "p2p_error": Value::Null,
            })
        }
        None => json!({
            "enabled": false,
            "p2p_transport": Value::Null,
            "p2p_peer_id": Value::Null,
            "p2p_listen_addresses": [],
            "p2p_shareable_address": Value::Null,
            "p2p_connected_peers": [],
            "p2p_enrolled_peer_count": Value::Null,
            "p2p_replicator_count": Value::Null,
            "p2p_hub_count": Value::Null,
            "p2p_admission": Value::Null,
            "p2p_sync_status": Value::Null,
            "p2p_error": Value::Null,
        }),
    }
}

pub fn resolve_p2p_peer_id(
    live_peer_id: Option<&str>,
    shareable_address: Option<&str>,
    listen_addresses: &[String],
    stored_peer_id: Option<&str>,
) -> Option<String> {
    normalize_optional_string(live_peer_id)
        .or_else(|| shareable_address.and_then(gents_p2p::p2p::peer_id_from_addr))
        .or_else(|| {
            listen_addresses
                .iter()
                .find_map(|addr| gents_p2p::p2p::peer_id_from_addr(addr))
        })
        .or_else(|| normalize_optional_string(stored_peer_id))
}

/// P2P administration and probes must eventually report an unavailable runtime
/// endpoint instead of leaving an interactive command waiting indefinitely.
pub fn p2p_http_client() -> Result<net::http::Client> {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<net::http::Client> = OnceLock::new();
    Ok(CLIENT
        .get_or_init(|| {
            gents_protocol::graphql::http_client_builder()
                .and_then(|builder| {
                    builder
                        .pool_idle_timeout(Some(
                            gents_protocol::graphql::POOLED_CONNECTION_IDLE_LIMIT,
                        ))
                        .timeout(std::time::Duration::from_secs(5))
                        .build()
                })
                .expect("building process-wide P2P HTTP client")
        })
        .clone())
}

#[derive(Debug, Deserialize)]
struct P2pReplicatorRow {
    #[serde(rename = "ID", default)]
    id: Option<String>,
    #[serde(rename = "Addresses", default)]
    addresses: Vec<String>,
    #[serde(rename = "CollectionIDs", default)]
    collection_ids: Vec<String>,
    #[serde(rename = "Filters", default)]
    filters: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Debug, Clone, Serialize)]
pub struct P2pReplicatorOutputRow {
    pub id: Option<String>,
    pub addresses: Vec<String>,
    pub collection_ids: Vec<String>,
    pub collection_names: Vec<String>,
    pub filtered_collections: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::load_live_http_p2p_status;
    use gents_service::home_state::{resolve_home_dir, write_runtime_state};
    use gents_service::state::StoredRuntimeState;
    use gents_store::config_client::GraphqlEndpoint;

    fn recorded(home: &std::path::Path, graphql: &str, peer_id: &str) -> StoredRuntimeState {
        StoredRuntimeState {
            home: home.display().to_string(),
            graphql: graphql.to_string(),
            node_name: "node".to_string(),
            node_did: "did:key:node".to_string(),
            default_agent_did: "did:key:agent".to_string(),
            p2p_transport: "pinc".to_string(),
            p2p_peer_id: Some(peer_id.to_string()),
            p2p_listen_addresses: Vec::new(),
            p2p_admission: None,
            p2p_hub_count: 0,
        }
    }

    #[nuclei::test]
    async fn p2p_status_reads_only_the_selected_homes_runtime_state() {
        let unreachable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let graphql = format!(
            "http://{}/api/v0/graphql",
            unreachable.local_addr().unwrap()
        );
        drop(unreachable);
        let endpoint = GraphqlEndpoint::anonymous(graphql.clone());

        let default_home = resolve_home_dir(None);
        std::fs::create_dir_all(&default_home).unwrap();
        write_runtime_state(
            &default_home,
            &recorded(&default_home, &graphql, "default-home-peer"),
        )
        .unwrap();
        let selected = tempfile::tempdir().unwrap();
        write_runtime_state(
            selected.path(),
            &recorded(selected.path(), &graphql, "selected-home-peer"),
        )
        .unwrap();

        let from_selected = load_live_http_p2p_status(Some(selected.path()), &endpoint).await;
        let without_home = load_live_http_p2p_status(None, &endpoint).await;
        std::fs::remove_file(default_home.join("runtime.json")).unwrap();

        assert_eq!(from_selected["p2p_peer_id"], "selected-home-peer");
        assert!(
            from_selected["p2p_replicator_count"].is_null(),
            "unreachable PINC runtime must not fabricate live counts: {from_selected}"
        );
        assert!(!from_selected["p2p_error"].is_null(), "{from_selected}");
        assert!(without_home["p2p_peer_id"].is_null(), "{without_home}");
        assert!(
            without_home["p2p_transport"].is_null(),
            "unreachable runtime without local state must not claim disabled: {without_home}"
        );
        assert!(!without_home["p2p_error"].is_null(), "{without_home}");
    }
}
