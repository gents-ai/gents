use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use gents_store::config_client::GraphqlEndpoint;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use gents_p2p::p2p::broadcast_gating::{
    count_active_enrolled_peers, decide_broadcast_activity, BroadcastActivity, BroadcastAudience,
    TransportMode,
};
use gents_service::args::P2pTransportArg;
use gents_service::state::StoredRuntimeState;

use crate::http_client::{http_get_json, normalize_optional_string};
use gents_service::home_state::read_runtime_state;

fn p2p_collection_names(
    collection_ids: &[String],
    collection_names_by_id: &BTreeMap<String, String>,
) -> Vec<String> {
    collection_ids
        .iter()
        .filter_map(|id| collection_names_by_id.get(id).cloned())
        .collect()
}

pub fn p2p_replicator_rows(
    rows: Vec<P2pReplicatorRow>,
    collection_names_by_id: &BTreeMap<String, String>,
) -> Vec<P2pReplicatorOutputRow> {
    rows.into_iter()
        .map(|row| {
            let collection_names =
                p2p_collection_names(&row.collection_ids, collection_names_by_id);
            P2pReplicatorOutputRow {
                id: row.id,
                addresses: row.addresses,
                collection_ids: row.collection_ids,
                collection_names,
            }
        })
        .collect()
}

pub async fn load_collection_name_by_id(
    client: &net::http::Client,
    api_base: &str,
) -> BTreeMap<String, String> {
    let Ok(collections) = http_get_json::<Vec<Value>>(
        client.get(format!("{api_base}/collections?get_inactive=true")),
    )
    .await
    else {
        return BTreeMap::new();
    };

    collections
        .into_iter()
        .filter_map(|row| {
            let id = collection_version_string_field(&row, &["CollectionID", "collection_id"])?;
            let name = collection_version_string_field(&row, &["Name", "name"])?;
            Some((id, name))
        })
        .collect()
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
        "p2p_broadcast_state",
        "p2p_broadcast_note",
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
fn recorded_runtime_state(
    home: Option<&Path>,
    graphql: &GraphqlEndpoint,
) -> Result<Option<StoredRuntimeState>> {
    let Some(home) = home else {
        return Ok(None);
    };
    Ok(read_runtime_state(home)?.filter(|state| state.graphql == graphql.url()))
}

pub async fn load_live_http_p2p_status(home: Option<&Path>, graphql: &GraphqlEndpoint) -> Value {
    match fetch_live_http_p2p_status(home, graphql).await {
        Ok(status) => status,
        Err(error) => {
            let runtime_state = recorded_runtime_state(home, graphql).ok().flatten();
            let mut status = persisted_p2p_status(runtime_state.as_ref());
            if let Some(map) = status.as_object_mut() {
                map.insert("p2p_error".to_string(), Value::String(error.to_string()));
            }
            status
        }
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

pub async fn fetch_live_http_p2p_status(
    home: Option<&Path>,
    graphql: &GraphqlEndpoint,
) -> Result<Value> {
    use crate::http::version::{NodeIdentityResponse, P2pShareableAddressResponse};
    let runtime_state = recorded_runtime_state(home, graphql)?;
    let api_base = gents_store::config_client::graphql_api_base(graphql.url())?;
    let identity =
        get_authorized_json::<NodeIdentityResponse>(graphql, &format!("{api_base}/node/identity"))
            .await
            .ok();
    let transport = runtime_state
        .as_ref()
        .map(|state| state.p2p_transport.as_str())
        .filter(|transport| !transport.is_empty())
        .unwrap_or(P2pTransportArg::None.as_str());
    if identity.is_some()
        && runtime_state
            .as_ref()
            .is_some_and(|state| state.p2p_transport == P2pTransportArg::None.as_str())
    {
        return Ok(persisted_p2p_status(runtime_state.as_ref()));
    }
    let listen_addresses: Vec<String> =
        get_authorized_json(graphql, &format!("{api_base}/p2p/info")).await?;
    let shareable_address: P2pShareableAddressResponse =
        get_authorized_json(graphql, &format!("{api_base}/p2p/shareable-address")).await?;
    let shareable_address = normalize_optional_string(shareable_address.address.as_deref())
        .context("runtime reported an empty shareable P2P address")?;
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
        match get_authorized_json::<Vec<Value>>(graphql, &format!("{api_base}/p2p/replicators"))
            .await
        {
            Ok(rows) => rows.len(),
            Err(_) => 0,
        };
    let enrolled_peer_count = count_active_enrolled_peers(
        &gents_store::config_client::ConfigAccess::Graphql(graphql.clone()),
    )
    .await;
    let hub_count = runtime_state
        .as_ref()
        .map(|state| state.p2p_hub_count)
        .unwrap_or_else(|| {
            home.and_then(|path| gents_service::network_settings::NetworkSettings::read(path).ok())
                .map_or(0, |settings| settings.p2p_hubs.len())
        });
    let broadcast_activity = decide_broadcast_activity(
        TransportMode::Enabled,
        BroadcastAudience {
            has_connected_peers: !connected_peers.is_empty(),
            has_enrolled_peers: enrolled_peer_count > 0,
            has_replicators: replicator_count > 0,
            has_hub: hub_count > 0,
        },
    );
    let broadcast_note = broadcast_note(broadcast_activity);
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
        "p2p_transport": if transport == P2pTransportArg::None.as_str() {
            P2pTransportArg::Pinc.as_str()
        } else {
            transport
        },
        "p2p_peer_id": peer_id,
        "p2p_listen_addresses": listen_addresses,
        "p2p_shareable_address": shareable_address,
        "p2p_connected_peers": connected_peers,
        "p2p_enrolled_peer_count": enrolled_peer_count,
        "p2p_replicator_count": replicator_count,
        "p2p_hub_count": hub_count,
        "p2p_broadcast_state": broadcast_activity.as_str(),
        "p2p_broadcast_note": broadcast_note,
        "p2p_admission": p2p_admission,
        "p2p_sync_status": sync_status,
        "p2p_error": Value::Null,
    }))
}

fn broadcast_note(activity: BroadcastActivity) -> Option<&'static str> {
    match activity {
        BroadcastActivity::IdleNoPeers => Some(
            "no connected peers, enrolled peers, replicators, or hubs; periodic peer heartbeats are idle while P2P stays ready to accept peers (DefraDB write-path gossip skip requires upstream defradb.rs hook; use --p2p-transport none or network.json to disable P2P)",
        ),
        BroadcastActivity::Disabled | BroadcastActivity::Active => None,
    }
}

pub async fn fetch_connected_peer_ids(graphql: &GraphqlEndpoint) -> Result<Vec<String>> {
    let api_base = gents_store::config_client::graphql_api_base(graphql.url())?;
    get_authorized_json(graphql, &format!("{api_base}/p2p/active-peers")).await
}

pub fn persisted_p2p_status(runtime_state: Option<&StoredRuntimeState>) -> Value {
    match runtime_state {
        Some(runtime_state) => {
            let enabled = runtime_state.p2p_transport != P2pTransportArg::None.as_str();
            let transport_mode = if enabled {
                TransportMode::Enabled
            } else {
                TransportMode::Disabled
            };
            let broadcast_activity = decide_broadcast_activity(
                transport_mode,
                BroadcastAudience {
                    has_hub: runtime_state.p2p_hub_count > 0,
                    ..BroadcastAudience::default()
                },
            );
            json!({
                "enabled": enabled,
                "p2p_transport": runtime_state.p2p_transport,
                "p2p_peer_id": runtime_state.p2p_peer_id,
                "p2p_listen_addresses": runtime_state.p2p_listen_addresses,
                "p2p_shareable_address": Value::Null,
                "p2p_connected_peers": [],
                "p2p_enrolled_peer_count": 0,
                "p2p_replicator_count": 0,
                "p2p_hub_count": runtime_state.p2p_hub_count,
                "p2p_broadcast_state": broadcast_activity.as_str(),
                "p2p_broadcast_note": broadcast_note(broadcast_activity),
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
            "p2p_transport": P2pTransportArg::None.as_str(),
            "p2p_peer_id": Value::Null,
            "p2p_listen_addresses": [],
            "p2p_shareable_address": Value::Null,
            "p2p_connected_peers": [],
            "p2p_enrolled_peer_count": 0,
            "p2p_replicator_count": 0,
            "p2p_hub_count": 0,
            "p2p_broadcast_state": BroadcastActivity::Disabled.as_str(),
            "p2p_broadcast_note": Value::Null,
            "p2p_admission": Value::Null,
            "p2p_sync_status": Value::Null,
            "p2p_error": Value::Null,
        }),
    }
}

fn peer_id_from_public_addr(value: &str) -> Option<String> {
    use defra_node::defra_pinc::parse_public_peer_addr;
    let value = normalize_optional_string(Some(value))?;
    parse_public_peer_addr(&value)
        .ok()
        .map(|(peer_id, _)| peer_id.to_string())
}

pub fn resolve_p2p_peer_id(
    live_peer_id: Option<&str>,
    shareable_address: Option<&str>,
    listen_addresses: &[String],
    stored_peer_id: Option<&str>,
) -> Option<String> {
    normalize_optional_string(live_peer_id)
        .or_else(|| shareable_address.and_then(peer_id_from_public_addr))
        .or_else(|| {
            listen_addresses
                .iter()
                .find_map(|addr| peer_id_from_public_addr(addr))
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

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct P2pReplicatorRow {
    #[serde(rename = "ID", default)]
    pub id: Option<String>,
    #[serde(rename = "Addresses", default)]
    pub addresses: Vec<String>,
    #[serde(rename = "CollectionIDs", default)]
    pub collection_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct P2pReplicatorOutputRow {
    pub id: Option<String>,
    pub addresses: Vec<String>,
    pub collection_ids: Vec<String>,
    pub collection_names: Vec<String>,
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
        assert!(without_home["p2p_peer_id"].is_null(), "{without_home}");
        assert!(!without_home["p2p_error"].is_null(), "{without_home}");
    }
}
