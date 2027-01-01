use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::cli::args::{P2pAccessArgs, P2pConnectArgs};
use crate::print_json;
use gents_host::http_client::endpoint_send;
use gents_p2p::p2p::P2P_CONNECT_HTTP_TIMEOUT;
use gents_protocol::operations::p2p::P2P_CONNECT_SUBPATH;
use gents_service::home_state::resolve_graphql_endpoint;
use gents_service::home_state::resolve_home_dir;

use super::p2p_probe_get;
use gents_host::p2p_status::fetch_live_http_p2p_status;
use gents_host::p2p_status::flatten_p2p_fields;
use gents_host::p2p_status::load_live_http_p2p_status;

pub(super) async fn p2p_connect(args: P2pConnectArgs) -> Result<()> {
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    connect_peer(&graphql, &args.peer).await?;
    let home_dir = resolve_home_dir(args.home.as_deref());
    let p2p = fetch_live_http_p2p_status(Some(&home_dir), &graphql).await?;
    let mut output = json!({
        "status": "connect_requested",
        "home": home_dir,
        "graphql": graphql,
        "peer": args.peer,
        "p2p": p2p,
    });
    if let Some(map) = output.as_object_mut() {
        let p2p_value = map.get("p2p").cloned().unwrap_or(Value::Null);
        flatten_p2p_fields(map, &p2p_value);
    }
    print_json(&output)?;
    Ok(())
}

/// Dials `POST <api_base>/p2p/connect` with [`P2P_CONNECT_HTTP_TIMEOUT`].
/// Always delegates to the runtime so upstream PINC can refresh peer addresses,
/// lift prior disconnects, or idempotently short-circuit already-connected peers.
async fn connect_peer(
    graphql: &gents_store::config_client::GraphqlEndpoint,
    peer: &str,
) -> Result<()> {
    let client =
        gents_host::p2p_status::p2p_http_client().context("building P2P connect HTTP client")?;
    let api_base = crate::graphql_access::graphql_api_base(graphql.url())?;
    let url = format!("{api_base}{P2P_CONNECT_SUBPATH}");
    let peers = vec![peer.to_owned()];
    endpoint_send(graphql, &|graphql| {
        graphql.authorize(
            client
                .post(&url)
                .timeout(P2P_CONNECT_HTTP_TIMEOUT)
                .json(&peers),
        )
    })
    .await?;
    Ok(())
}

pub(super) async fn p2p_diagnose(args: P2pAccessArgs) -> Result<()> {
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let api_base = crate::graphql_access::graphql_api_base(graphql.url())?;
    let home_dir = resolve_home_dir(args.home.as_deref());
    let p2p = load_live_http_p2p_status(Some(&home_dir), &graphql).await;
    let checks = json!({
        "info": p2p_probe_get(&graphql, &format!("{api_base}/p2p/info")).await,
        "shareable_address": p2p_probe_get(&graphql, &format!("{api_base}/p2p/shareable-address")).await,
        "peers": p2p_probe_get(&graphql, &format!("{api_base}/p2p/active-peers")).await,
        "collections": p2p_probe_get(&graphql, &format!("{api_base}/p2p/collections")).await,
        "replicators": p2p_probe_get(&graphql, &format!("{api_base}/p2p/replicators")).await,
        "documents": p2p_probe_get(&graphql, &format!("{api_base}/p2p/documents")).await,
    });
    let ok = checks.as_object().is_some_and(|map| {
        map.values()
            .all(|value| value.get("ok") == Some(&Value::Bool(true)))
    });
    let mut output = json!({
        "status": if ok { "ok" } else { "degraded" },
        "home": home_dir,
        "graphql": graphql,
        "p2p": p2p,
        "checks": {
            "p2p": checks
        }
    });
    if let Some(map) = output.as_object_mut() {
        let p2p_value = map.get("p2p").cloned().unwrap_or(Value::Null);
        flatten_p2p_fields(map, &p2p_value);
    }
    print_json(&output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use gents_store::config_client::GraphqlEndpoint;

    use super::connect_peer;

    #[nuclei::test]
    async fn connect_posts_peer_payload_directly_without_active_peers_precheck() {
        let peer_a = defra_node::defra_pinc::peer_id_from_seeds(
            &defra_node::defra_pinc::PeerSeeds::from_arrays([11; 32], [11; 32]),
        )
        .unwrap()
        .to_string();
        let addr_a = format!("{peer_a}@127.0.0.1:19211");

        let active_peers_calls = Arc::new(AtomicUsize::new(0));
        let connect_calls = Arc::new(AtomicUsize::new(0));
        let received_payloads: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let active_for_route = active_peers_calls.clone();
        let calls_for_route = connect_calls.clone();
        let payloads_for_route = received_payloads.clone();
        let router = Router::new()
            .route(
                "/api/v0/p2p/active-peers",
                get(move || {
                    let calls = active_for_route.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Json(Vec::<String>::new())
                    }
                }),
            )
            .route(
                "/api/v0/p2p/connect",
                post(move |Json(peers): Json<Vec<String>>| {
                    let calls = calls_for_route.clone();
                    let payloads = payloads_for_route.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        payloads.lock().unwrap().push(peers);
                        StatusCode::OK
                    }
                }),
            );
        let (addr, _server) = gents_store::test_support::spawn_test_router(router).await;
        let graphql = GraphqlEndpoint::anonymous(format!("http://{addr}/api/v0/graphql"));

        connect_peer(&graphql, &addr_a)
            .await
            .expect("POST /api/v0/p2p/connect should succeed");
        assert_eq!(
            active_peers_calls.load(Ordering::SeqCst),
            0,
            "connect_peer must not pre-query /p2p/active-peers"
        );
        assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *received_payloads.lock().unwrap(),
            vec![vec![addr_a.clone()]]
        );
    }

    #[nuclei::test]
    async fn connect_surfaces_connect_url_and_status_on_error() {
        let peer_b = defra_node::defra_pinc::peer_id_from_seeds(
            &defra_node::defra_pinc::PeerSeeds::from_arrays([33; 32], [33; 32]),
        )
        .unwrap()
        .to_string();
        let addr_b = format!("{peer_b}@127.0.0.1:19233");

        let connect_calls = Arc::new(AtomicUsize::new(0));
        let calls_for_route = connect_calls.clone();
        let router = Router::new().route(
            "/api/v0/p2p/connect",
            post(move |Json(peers): Json<Vec<String>>| {
                let calls = calls_for_route.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(peers.len(), 1);
                    (StatusCode::UNAUTHORIZED, "unauthorized")
                }
            }),
        );
        let (addr, _server) = gents_store::test_support::spawn_test_router(router).await;
        let graphql = GraphqlEndpoint::anonymous(format!("http://{addr}/api/v0/graphql"));

        let error = connect_peer(&graphql, &addr_b)
            .await
            .expect_err("401 from /p2p/connect must fail");
        assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("/api/v0/p2p/connect") && rendered.contains("401"),
            "error must report /api/v0/p2p/connect and status 401, got: {rendered}"
        );
        assert!(
            !rendered.contains("/api/v0/graphql"),
            "error must not blame /api/v0/graphql: {rendered}"
        );
    }
}
