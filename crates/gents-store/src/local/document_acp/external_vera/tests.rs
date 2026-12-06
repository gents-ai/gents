use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::{routing::post, Json, Router};
use serde_json::{json, Value};

use super::{
    normalize_rpc_urls, parse_rpc_url, select_healthy_rpc_url_with_timeout, validate_chain_id,
    validate_consensus_key, VeraNodeStatus, CONSENSUS_KEY_BYTES, MAX_NODE_STATUS_RESPONSE_BYTES,
};
use crate::local::document_acp::{
    accepts_deployment, policy_ids_for_connection, record, recorded_connection,
    recorded_deployment, Deployment, DocumentAcpError, VeraClusterTrust, VeraConnection,
    VeraDeploymentAnchor,
};

/// Valid 96-byte BLS12-381 G2 consensus public key (192 hex chars).
const VALID_CONSENSUS_KEY: &str = "92b050b6fbe80695b5d56835e978918e37c8707a7fad09a01ae782d4c3170c9baa4c2c196b36eac6b78ceb210b287aeb0727ef1c60e48042142f7bcc8b6382305cd50c5a4542c44ec72a4de6640c194f8ef36bea1dbed168ab6fd8681d910d55";

fn sample_did() -> identity::Did {
    identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76").unwrap()
}

fn sample_anchor(rpc_urls: Vec<String>) -> VeraDeploymentAnchor {
    VeraDeploymentAnchor {
        host_node: "node-host-1".to_owned(),
        group: "group-1".to_owned(),
        account: sample_did(),
        deployment: 42,
        consensus_key: VALID_CONSENSUS_KEY.to_owned(),
        genesis_id: [0xab; 32],
        finality_transition: None,
        rpc_urls,
    }
}

async fn spawn_mock_rpc<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
where
    F: Fn(Value) -> (axum::http::StatusCode, Value) + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    let app = Router::new().route(
        "/",
        post(move |Json(body): Json<Value>| {
            let handler = Arc::clone(&handler);
            async move {
                let (status, payload) = handler(body);
                (status, Json(payload))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn status_ok(
    chain_id: u64,
    finalized_height: Option<u64>,
    head_height: Option<u64>,
    backfilling: bool,
) -> (axum::http::StatusCode, Value) {
    (
        axum::http::StatusCode::OK,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "chainId": chain_id,
                "validatorIndex": 0,
                "validatorCount": 4,
                "uptimeSecs": 120,
                "finalizedHeight": finalized_height,
                "headHeight": head_height,
                "backfilling": backfilling,
            }
        }),
    )
}

async fn spawn_closing_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn rpc_url_validation_accepts_http_and_https_and_rejects_invalid_inputs() {
    assert_eq!(
        parse_rpc_url("  http://minisforum-1:9845  ").unwrap(),
        "http://minisforum-1:9845"
    );
    assert_eq!(
        parse_rpc_url("HTTP://MINISFORUM-1:9845/").unwrap(),
        "http://minisforum-1:9845"
    );
    assert_eq!(
        parse_rpc_url("HTTPS://VERA.Tailnet.ts.net:9845/rpc").unwrap(),
        "https://vera.tailnet.ts.net:9845/rpc"
    );
    assert_eq!(
        parse_rpc_url("http://100.64.0.1:9845/").unwrap(),
        "http://100.64.0.1:9845"
    );

    for bad in [
        "",
        "   ",
        "minisforum-1:9845",
        "ws://minisforum-1:9845",
        "ftp://minisforum-1:9845",
        "http://",
        "http://user:pass@minisforum-1:9845",
        "http://minisforum-1:9845?token=secret",
        "http://minisforum-1:9845/rpc?key=val",
        "http://minisforum-1:9845#section",
    ] {
        let error = parse_rpc_url(bad).expect_err(&format!("expected {bad:?} to be rejected"));
        assert!(
            matches!(error, DocumentAcpError::InvalidRpcUrl { .. }),
            "unexpected error for {bad:?}: {error}"
        );
    }
}

#[test]
fn normalize_rpc_urls_deduplicates_preserving_order_and_rejects_empty() {
    let normalized = normalize_rpc_urls([
        "HTTP://MINISFORUM-1:9845/",
        " http://minisforum-2:9845 ",
        "http://minisforum-1:9845",
        "http://MINISFORUM-1:9845/",
        "http://workstation-1:9845",
        "http://workstation-2:9845",
    ])
    .unwrap();
    assert_eq!(
        normalized,
        vec![
            "http://minisforum-1:9845",
            "http://minisforum-2:9845",
            "http://workstation-1:9845",
            "http://workstation-2:9845",
        ]
    );
    assert!(matches!(
        normalize_rpc_urls(Vec::<String>::new()),
        Err(DocumentAcpError::EmptyRpcUrls)
    ));
}

#[test]
fn cluster_trust_validation_enforces_chain_id_and_96_byte_bls_key() {
    assert_eq!(
        validate_consensus_key(&format!("0x{}", VALID_CONSENSUS_KEY.to_uppercase())).unwrap(),
        VALID_CONSENSUS_KEY
    );
    assert_eq!(
        validate_consensus_key(VALID_CONSENSUS_KEY).unwrap(),
        VALID_CONSENSUS_KEY
    );
    validate_chain_id(1).unwrap();
    assert!(matches!(
        validate_chain_id(0),
        Err(DocumentAcpError::InvalidClusterTrust { .. })
    ));

    let trust = VeraClusterTrust {
        chain_id: 7,
        consensus_key: format!("0X{}", VALID_CONSENSUS_KEY.to_uppercase()),
        finality_transition: None,
    }
    .into_validated()
    .unwrap();
    assert_eq!(trust.chain_id, 7);
    assert_eq!(trust.consensus_key, VALID_CONSENSUS_KEY);

    for bad_key in [
        "".to_owned(),
        "not-hex".to_owned(),
        "aa".repeat(32),
        "bb".repeat(48),
        "cc".repeat(CONSENSUS_KEY_BYTES + 1),
        "00".repeat(CONSENSUS_KEY_BYTES),
    ] {
        let err = validate_consensus_key(&bad_key).expect_err(&format!("expected {bad_key} error"));
        assert!(
            matches!(err, DocumentAcpError::InvalidClusterTrust { .. }),
            "unexpected error for {bad_key}: {err}"
        );
    }
}

#[test]
fn external_connection_serde_round_trips_and_supports_legacy_single_rpc_url() {
    let urls = vec![
        "http://minisforum-1:9845".to_owned(),
        "http://minisforum-2:9845".to_owned(),
        "http://workstation-1:9845".to_owned(),
        "http://workstation-2:9845".to_owned(),
    ];
    let host = VeraConnection::ExternalHost {
        rpc_urls: urls.clone(),
        account: sample_did(),
        deployment: 42,
        consensus_key: VALID_CONSENSUS_KEY.to_owned(),
        finality_transition: None,
    };
    let encoded = serde_json::to_value(&host).unwrap();
    assert_eq!(encoded["role"], "externalhost");
    assert_eq!(encoded["rpc_urls"], json!(urls));
    let decoded: VeraConnection = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, host);

    let legacy_host_json = json!({
        "role": "externalhost",
        "rpc_url": "http://minisforum-1:9845",
        "account": sample_did().as_str(),
        "deployment": 42,
        "consensus_key": VALID_CONSENSUS_KEY,
    });
    let legacy_host: VeraConnection = serde_json::from_value(legacy_host_json).unwrap();
    assert_eq!(
        legacy_host.rpc_urls(),
        Some(&["http://minisforum-1:9845".to_owned()][..])
    );

    let legacy_follower_json = json!({
        "role": "externalfollower",
        "rpc_url": "http://minisforum-1:9845",
        "anchor": {
            "host_node": "node-host-1",
            "group": "group-1",
            "account": sample_did().as_str(),
            "deployment": 42,
            "consensus_key": VALID_CONSENSUS_KEY,
            "genesis_id": vec![0xab_u8; 32],
        },
        "device_registration": null,
    });
    let legacy_follower: VeraConnection = serde_json::from_value(legacy_follower_json).unwrap();
    assert_eq!(
        legacy_follower.rpc_urls(),
        Some(&["http://minisforum-1:9845".to_owned()][..])
    );
    assert!(legacy_follower.is_external());
    assert!(legacy_follower.is_follower());

    let empty_urls_json = json!({
        "role": "externalhost",
        "rpc_urls": [],
        "account": sample_did().as_str(),
        "deployment": 42,
        "consensus_key": VALID_CONSENSUS_KEY,
    });
    assert!(serde_json::from_value::<VeraConnection>(empty_urls_json).is_err());

    let duplicate_field_json = json!({
        "role": "externalhost",
        "rpc_url": "http://minisforum-1:9845",
        "rpc_urls": ["http://minisforum-2:9845"],
        "account": sample_did().as_str(),
        "deployment": 42,
        "consensus_key": VALID_CONSENSUS_KEY,
    });
    assert!(serde_json::from_value::<VeraConnection>(duplicate_field_json).is_err());

    let unknown_field_json = json!({
        "role": "externalhost",
        "rpc_urls": ["http://minisforum-1:9845"],
        "account": sample_did().as_str(),
        "deployment": 42,
        "consensus_key": VALID_CONSENSUS_KEY,
        "extra": true,
    });
    assert!(serde_json::from_value::<VeraConnection>(unknown_field_json).is_err());
}

#[test]
fn deployment_anchor_omits_empty_rpc_urls_and_preserves_external_rpc_urls() {
    let embedded_anchor = sample_anchor(Vec::new());
    let embedded_json = serde_json::to_value(&embedded_anchor).unwrap();
    assert!(embedded_json.get("rpc_urls").is_none());
    let parsed_embedded: VeraDeploymentAnchor = serde_json::from_value(embedded_json).unwrap();
    assert_eq!(parsed_embedded, embedded_anchor);

    let external_anchor = sample_anchor(vec![
        "http://minisforum-1:9845".to_owned(),
        "http://minisforum-2:9845".to_owned(),
    ]);
    let external_json = serde_json::to_value(&external_anchor).unwrap();
    assert_eq!(
        external_json["rpc_urls"],
        json!(["http://minisforum-1:9845", "http://minisforum-2:9845"])
    );
    let parsed_external: VeraDeploymentAnchor = serde_json::from_value(external_json).unwrap();
    assert_eq!(parsed_external, external_anchor);
}

#[test]
fn inconsistent_finality_pins_are_refused_for_hosts_and_followers() {
    use std::num::NonZeroU64;

    let mut checkpoint = super::super::VeraFinalityCheckpoint {
        activation_commitment: [0x67; 32],
        activation_epoch: NonZeroU64::new(3).unwrap(),
        epoch_length: NonZeroU64::new(32).unwrap(),
        required_through: NonZeroU64::new(2).unwrap(),
    };
    for required_through in [NonZeroU64::new(2).unwrap(), NonZeroU64::MAX] {
        checkpoint.required_through = required_through;
        let urls = vec!["http://127.0.0.1:9845".to_owned()];
        let mut anchor = sample_anchor(urls.clone());
        anchor.finality_transition = Some(checkpoint.clone());
        let transition = super::super::VeraClusterTransition {
            genesis_id: anchor.genesis_id,
            checkpoint: checkpoint.clone(),
        };
        let trust = VeraClusterTrust {
            chain_id: anchor.deployment,
            consensus_key: anchor.consensus_key.clone(),
            finality_transition: Some(transition.clone()),
        };
        let host = VeraConnection::ExternalHost {
            rpc_urls: urls.clone(),
            account: anchor.account.clone(),
            deployment: anchor.deployment,
            consensus_key: anchor.consensus_key.clone(),
            finality_transition: Some(transition),
        };
        let follower = VeraConnection::ExternalFollower {
            rpc_urls: urls,
            anchor,
            device_registration: None,
        };
        for result in [
            trust.validate(),
            trust.into_validated().map(drop),
            host.validate(),
            follower.validate(),
        ] {
            assert!(matches!(
                result,
                Err(DocumentAcpError::InvalidClusterTrust { .. })
            ));
        }
    }
}

#[test]
fn persisted_deployment_preserves_external_connection_and_shared_account_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let urls = vec![
        "http://minisforum-1:9845".to_owned(),
        "http://minisforum-2:9845".to_owned(),
    ];
    let checkpoint = super::super::VeraFinalityCheckpoint {
        activation_commitment: [0x67; 32],
        activation_epoch: 3.try_into().unwrap(),
        epoch_length: 32.try_into().unwrap(),
        required_through: 4.try_into().unwrap(),
    };
    let connection = VeraConnection::ExternalHost {
        rpc_urls: urls.clone(),
        account: sample_did(),
        deployment: 42,
        consensus_key: VALID_CONSENSUS_KEY.to_owned(),
        finality_transition: Some(super::super::VeraClusterTransition {
            genesis_id: [0xab; 32],
            checkpoint: checkpoint.clone(),
        }),
    };
    let deployment = Deployment {
        consensus_key: VALID_CONSENSUS_KEY.to_owned(),
        connection: connection.clone(),
        transport: None,
    };
    record(dir.path(), &deployment).unwrap();

    let reloaded = recorded_deployment(dir.path()).unwrap().unwrap();
    assert_eq!(reloaded, deployment);
    let reloaded_conn = recorded_connection(dir.path()).unwrap().unwrap();
    assert_eq!(reloaded_conn.shared_account(), Some(&sample_did()));
    assert_eq!(reloaded_conn.rpc_urls(), Some(urls.as_slice()));
    assert_eq!(
        policy_ids_for_connection(Some(&reloaded_conn)),
        gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2()
    );

    let mut anchor = sample_anchor(Vec::new());
    anchor.finality_transition = Some(checkpoint);
    let follower = VeraConnection::ExternalFollower {
        rpc_urls: urls,
        anchor,
        device_registration: None,
    };
    let restored: VeraConnection =
        serde_json::from_slice(&serde_json::to_vec(&follower).unwrap()).unwrap();
    assert_eq!(restored, follower);
    assert_eq!(follower.shared_account(), Some(&sample_did()));
    assert_eq!(
        policy_ids_for_connection(Some(&follower)),
        gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2()
    );

    // External modes never accept an embedded Vera validator (`hosted = true`).
    assert!(accepts_deployment(true, false, true));
    assert!(!accepts_deployment(true, true, true));
}

#[tokio::test]
async fn failover_prefers_configured_order_on_equal_height() {
    let (url1, h1) = spawn_mock_rpc(|body| {
        assert_eq!(body["method"], "vera_nodeStatus");
        assert_eq!(body["jsonrpc"], "2.0");
        status_ok(42, Some(100), Some(100), false)
    })
    .await;
    let (url2, h2) = spawn_mock_rpc(|_| status_ok(42, Some(100), Some(100), false)).await;

    let selected = select_healthy_rpc_url_with_timeout(
        &[url1.clone(), url2.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(selected.url, url1);
    assert_eq!(
        selected.status,
        VeraNodeStatus {
            chain_id: 42,
            finalized_height: Some(100),
            head_height: Some(100),
            backfilling: false,
        }
    );

    h1.abort();
    h2.abort();
}

#[tokio::test]
async fn failover_skips_unreachable_http_error_and_rpc_error_endpoints() {
    let (dead, h_dead) = spawn_closing_server().await;
    let (http_err, h_http) =
        spawn_mock_rpc(|_| (axum::http::StatusCode::SERVICE_UNAVAILABLE, json!({}))).await;
    let (rpc_err, h_rpc) = spawn_mock_rpc(|_| {
        (
            axum::http::StatusCode::OK,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "error": { "code": -32000, "message": "validator restarting" }
            }),
        )
    })
    .await;
    let (healthy, h_ok) = spawn_mock_rpc(|_| status_ok(42, Some(55), Some(56), false)).await;

    let selected = select_healthy_rpc_url_with_timeout(
        &[dead, http_err, rpc_err, healthy.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(selected.url, healthy);
    assert_eq!(selected.status.finalized_height, Some(55));

    h_dead.abort();
    h_http.abort();
    h_rpc.abort();
    h_ok.abort();
}

#[tokio::test]
async fn failover_ranks_non_backfilling_and_highest_finalized_height() {
    let (lagging, h_lag) = spawn_mock_rpc(|_| status_ok(42, Some(80), Some(80), false)).await;
    let (backfilling, h_bf) = spawn_mock_rpc(|_| status_ok(42, Some(500), Some(500), true)).await;
    let (leading, h_lead) = spawn_mock_rpc(|_| status_ok(42, Some(120), Some(121), false)).await;
    let (genesis_only, h_gen) = spawn_mock_rpc(|_| status_ok(42, None, None, false)).await;

    let selected = select_healthy_rpc_url_with_timeout(
        &[lagging, backfilling, genesis_only, leading.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(selected.url, leading);
    assert_eq!(selected.status.finalized_height, Some(120));

    h_lag.abort();
    h_bf.abort();
    h_lead.abort();
    h_gen.abort();
}

#[tokio::test]
async fn failover_accepts_genesis_node_when_no_finalized_height_yet() {
    let (url, handle) = spawn_mock_rpc(|_| status_ok(42, None, None, false)).await;

    let selected =
        select_healthy_rpc_url_with_timeout(std::slice::from_ref(&url), 42, Duration::from_secs(2))
            .await
            .unwrap();
    assert_eq!(selected.url, url);
    assert_eq!(selected.status.finalized_height, None);

    handle.abort();
}

#[tokio::test]
async fn failover_rejects_wrong_chain_id_and_reports_all_failures() {
    let (wrong_chain, h_wrong) =
        spawn_mock_rpc(|_| status_ok(999, Some(500), Some(500), false)).await;
    let (right_chain, h_right) = spawn_mock_rpc(|_| status_ok(42, Some(10), Some(10), false)).await;

    let selected = select_healthy_rpc_url_with_timeout(
        &[wrong_chain.clone(), right_chain.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(selected.url, right_chain);

    let (dead, h_dead) = spawn_closing_server().await;
    let err = select_healthy_rpc_url_with_timeout(
        &[wrong_chain.clone(), dead.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(err, DocumentAcpError::ExternalEndpointUnavailable { .. }),
        "unexpected error: {msg}"
    );
    assert!(msg.contains("chain_id mismatch"), "{msg}");
    assert!(msg.contains(&wrong_chain), "{msg}");
    assert!(msg.contains(&dead), "{msg}");

    h_dead.abort();
    h_wrong.abort();
    h_right.abort();
}

#[tokio::test]
async fn failover_rejects_redirect_without_following() {
    let hits = Arc::new(AtomicUsize::new(0));
    let target_hits = Arc::clone(&hits);
    let (healthy_target, h_target) = spawn_mock_rpc(move |_| {
        target_hits.fetch_add(1, Ordering::SeqCst);
        status_ok(42, Some(100), Some(100), false)
    })
    .await;

    let location = healthy_target.clone();
    let redirect_app = Router::new().route(
        "/",
        post(move || {
            let location = location.clone();
            async move {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::TEMPORARY_REDIRECT)
                    .header(axum::http::header::LOCATION, location)
                    .body(axum::body::Body::empty())
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect_url = format!("http://{}", listener.local_addr().unwrap());
    let h_redirect = tokio::spawn(async move {
        let _ = axum::serve(listener, redirect_app).await;
    });

    let err = select_healthy_rpc_url_with_timeout(
        std::slice::from_ref(&redirect_url),
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, DocumentAcpError::ExternalEndpointUnavailable { .. }),
        "unexpected error: {err}"
    );
    assert!(err.to_string().contains("307"), "{err}");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "health probe must not follow HTTP redirects"
    );

    let selected = select_healthy_rpc_url_with_timeout(
        &[redirect_url, healthy_target.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(selected.url, healthy_target);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    h_redirect.abort();
    h_target.abort();
}

#[tokio::test]
async fn failover_rejects_oversized_node_status_response() {
    let padding = "x".repeat(MAX_NODE_STATUS_RESPONSE_BYTES + 1024);

    // Fixed-length oversized response (triggers Content-Length fast path).
    let fixed_padding = padding.clone();
    let (fixed_oversized, h_fixed) = spawn_mock_rpc(move |_| {
        (
            axum::http::StatusCode::OK,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": { "chainId": 42, "padding": fixed_padding }
            }),
        )
    })
    .await;

    // Chunked streaming oversized response without Content-Length (triggers chunk cap).
    let stream_app = Router::new().route(
        "/",
        post(move || {
            let chunks = (0..6).map(|_| Ok::<_, std::io::Error>(vec![b'a'; 16 * 1024]));
            async move {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .body(axum::body::Body::from_stream(futures::stream::iter(chunks)))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let chunked_oversized = format!("http://{}", listener.local_addr().unwrap());
    let h_chunked = tokio::spawn(async move {
        let _ = axum::serve(listener, stream_app).await;
    });

    let err = select_healthy_rpc_url_with_timeout(
        &[fixed_oversized.clone(), chunked_oversized.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("exceeds"), "{msg}");
    assert!(msg.contains(&fixed_oversized), "{msg}");
    assert!(msg.contains(&chunked_oversized), "{msg}");

    let (healthy, h_ok) = spawn_mock_rpc(|_| status_ok(42, Some(77), Some(77), false)).await;
    let selected = select_healthy_rpc_url_with_timeout(
        &[fixed_oversized, chunked_oversized, healthy.clone()],
        42,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(selected.url, healthy);

    h_fixed.abort();
    h_chunked.abort();
    h_ok.abort();
}

#[cfg(feature = "vera")]
#[tokio::test]
async fn external_configure_never_creates_embedded_node_dir_and_reopens_with_failover() {
    use crate::identity::{KeyIdentity, NodeIdentity};
    use crate::local::document_acp::{
        configure, configure_fresh, configure_preflight, node_dir, DocumentAcp,
    };
    use crate::local::store_key::StoreKey;

    let dir = tempfile::tempdir().unwrap();
    let node_key: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(dir.path().join("node.key"), None).unwrap());
    let store_key = StoreKey::from_host(&[7; 32]).unwrap();
    let (dead, h_dead) = spawn_closing_server().await;
    let (healthy, handle) = spawn_mock_rpc(|_| status_ok(42, Some(10), Some(10), false)).await;

    let connection = VeraConnection::ExternalHost {
        rpc_urls: vec![dead.clone(), healthy.clone()],
        account: sample_did(),
        deployment: 42,
        consensus_key: VALID_CONSENSUS_KEY.to_owned(),
        finality_transition: None,
    };

    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();

    // Fresh configure succeeds via failover to healthy endpoint without creating embedded vera/node.
    // Also exercises canonicalization of an uppercase 0X-prefixed consensus_key.
    let uncanonical = VeraConnection::ExternalHost {
        rpc_urls: vec![dead.clone(), healthy.clone()],
        account: sample_did(),
        deployment: 42,
        consensus_key: format!(" 0X{} ", VALID_CONSENSUS_KEY.to_uppercase()),
        finality_transition: None,
    };
    configure_fresh(
        defra_node::Node::builder(),
        &data,
        &store_key,
        DocumentAcp::Vera,
        &node_key,
        &uncanonical,
    )
    .await
    .unwrap();
    assert!(!node_dir(&data).exists());

    // Persist deployment record (as FreshBackendStore does) and verify reopen (preflight + serve)
    // works with no embedded vera/node directory and fails over past the dead endpoint.
    record(
        &data,
        &Deployment {
            consensus_key: VALID_CONSENSUS_KEY.to_owned(),
            connection,
            transport: None,
        },
    )
    .unwrap();

    configure_preflight(
        defra_node::Node::builder(),
        &data,
        &store_key,
        DocumentAcp::Vera,
        &node_key,
    )
    .await
    .unwrap();
    configure(
        defra_node::Node::builder(),
        &data,
        &store_key,
        DocumentAcp::Vera,
        &node_key,
    )
    .await
    .unwrap();
    assert!(!node_dir(&data).exists());

    h_dead.abort();
    handle.abort();
}

#[cfg(feature = "vera")]
#[path = "live_finality.rs"]
mod live_finality;
