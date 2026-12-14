use defra_node::PincConfig;

#[derive(Debug, Clone)]
pub struct TestP2pAdmission {
    pub max_concurrent_push_tasks: usize,
    pub max_concurrent_dag_fetches: usize,
    pub max_pending_dags: usize,
    pub rate_limit_burst: u32,
    pub rate_limit_rate: f64,
}

impl Default for TestP2pAdmission {
    fn default() -> Self {
        Self {
            max_concurrent_push_tasks: p2p::sync::DEFAULT_MAX_CONCURRENT_PUSH_TASKS,
            max_concurrent_dag_fetches: p2p::sync::DEFAULT_MAX_CONCURRENT_DAG_FETCHES,
            max_pending_dags: p2p::sync::DEFAULT_MAX_PENDING_DAGS,
            rate_limit_burst: p2p::sync::DEFAULT_RATE_LIMIT_BURST,
            rate_limit_rate: p2p::sync::DEFAULT_RATE_LIMIT_RATE,
        }
    }
}

impl TestP2pAdmission {
    pub fn single_push_worker() -> Self {
        Self {
            max_concurrent_push_tasks: 1,
            ..Self::default()
        }
    }
}

pub fn test_p2p_config(admission: &TestP2pAdmission, data_path: &std::path::Path) -> PincConfig {
    PincConfig {
        bind: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        secret_key_path: Some(data_path.join("p2p.key")),
        peer_key: defra_node::PeerKeySource::File,
        load_persisted_collections: true,
        sync: defra_node::SyncTuning {
            max_concurrent_dag_fetches: admission.max_concurrent_dag_fetches,
            max_concurrent_push_tasks: admission.max_concurrent_push_tasks,
            rate_limit_burst: admission.rate_limit_burst,
            rate_limit_rate: admission.rate_limit_rate,
            max_doc_sync_request_doc_ids: p2p::sync::DEFAULT_MAX_DOC_SYNC_REQUEST_DOC_IDS,
            max_pending_dags: admission.max_pending_dags,
            publish_document_topics: false,
            ..Default::default()
        },
        ..Default::default()
    }
}

use std::time::Duration;

use defra_node::Node as EmbeddedNode;

pub async fn wait_for_listen_addr(node: &EmbeddedNode) -> String {
    let p2p = crate::node_access::operations(node).expect("P2P enabled");
    let addresses = nuclei::time::timeout(Duration::from_secs(10), p2p.listen_addresses())
        .await
        .expect("P2P listen-address deadline")
        .expect("P2P listen addresses");
    addresses
        .into_iter()
        .find(|address| {
            defra_node::defra_pinc::parse_public_peer_addr(address).is_ok_and(|(_, direct)| {
                direct.iter().any(|addr| {
                    addr.as_str()
                        .parse::<std::net::SocketAddr>()
                        .is_ok_and(|socket| socket.ip().is_loopback())
                })
            })
        })
        .expect("the loopback P2P endpoint must be bound when the node is created")
}

pub async fn wait_for_connected_peer(node: &EmbeddedNode) {
    let deadline = nuclei::time::Instant::now() + Duration::from_secs(10);
    let mut changes = node.subscribe(&[defra_node::EventName::PeerConnection]);
    loop {
        let peers = crate::node_access::operations(node)
            .expect("P2P enabled")
            .connected_peers()
            .await
            .expect("connected peers");
        if !peers.is_empty() {
            return;
        }
        nuclei::time::timeout_at(deadline, changes.recv())
            .await
            .expect("no connected peer before the connection deadline")
            .expect("peer connection subscription closed");
    }
}

pub struct LoopbackEndpoint {
    pub transport: defra_node::defra_pinc::PincTransport,
    pub events: p2p::sync::DispatchReceiver<
        p2p::transport::TransportEvent<
            <defra_node::defra_pinc::PincTransport as p2p::transport::P2PTransport>::ResponseToken,
        >,
    >,
    pub network: p2p::network::Network,
    task: edge::Task<()>,
}

impl LoopbackEndpoint {
    pub async fn start() -> Self {
        use defra_node::defra_pinc::{generate_seed, spawn_endpoint, PincEndpointConfig};
        let config = PincEndpointConfig::new(
            generate_seed().expect("generate loopback pinc seed"),
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        );
        let edge = crate::test_support::test_edge();
        let (transport, events, _, task) = spawn_endpoint(config, edge.clone()).await.unwrap();
        Self {
            transport,
            events,
            network: p2p::network::Network::on(edge),
            task,
        }
    }

    pub async fn shutdown(self) {
        use p2p::transport::P2PTransport;
        self.transport.shutdown().await.unwrap();
        self.task.await.unwrap();
    }
}
