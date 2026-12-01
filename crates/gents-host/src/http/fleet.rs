use gents_store::config_client::GraphqlEndpoint;
use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Utc};
use gents_protocol::client_protocol::RequestLifecycleState;
use gents_protocol::document_query::{
    fields::{agent_request, node_readiness},
    Direction, Filter, Query, Selection,
};
use gents_protocol::row::{decode_node_readiness_snapshot, NodeReadinessRow};
use gents_protocol::views::View;
use serde::{Deserialize, Serialize};

use gents_store::config_client::ConfigAccess;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetSnapshot {
    pub generated_at: String,
    pub agents: Vec<FleetAgent>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetAgent {
    pub node_did: String,
    pub process_state: String,
    pub active: i64,
    pub pending: i64,
    pub last_seen: String,
}

#[derive(Debug, Deserialize)]
struct FleetRequestRow {
    #[serde(default)]
    node_did: Option<String>,
    #[serde(default)]
    lifecycle_state: Option<RequestLifecycleState>,
}

#[derive(Debug, Deserialize)]
struct FleetEnvelope {
    #[serde(rename = "NodeReadiness", default)]
    readiness: Vec<NodeReadinessRow>,
    #[serde(rename = "AgentRequest", default)]
    requests: Vec<FleetRequestRow>,
}

struct FleetReadinessView<'a> {
    node_dids: &'a [String],
}

impl View for FleetReadinessView<'_> {
    type Collection = node_readiness::Doc;
    type Row = NodeReadinessRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        Query::select(
            Selection::new()
                .field(node_readiness::NODE_DID)
                .field(node_readiness::SNAPSHOT_JSON)
                .field(node_readiness::UPDATED_AT),
        )
        .filter(Filter::any_of(node_readiness::NODE_DID, self.node_dids))
        .order_by(node_readiness::NODE_DID, Direction::Asc)
    }
}

struct FleetActiveRequestsView<'a> {
    node_dids: &'a [String],
}

impl View for FleetActiveRequestsView<'_> {
    type Collection = agent_request::Doc;
    type Row = FleetRequestRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        let active_states = RequestLifecycleState::ALL
            .into_iter()
            .filter(|state| state.is_active_runtime())
            .map(RequestLifecycleState::as_str);
        Query::select(
            Selection::new()
                .field(agent_request::NODE_DID)
                .field(agent_request::LIFECYCLE_STATE),
        )
        .filter(Filter::any_of(agent_request::NODE_DID, self.node_dids))
        .filter(Filter::any_of(
            agent_request::LIFECYCLE_STATE,
            active_states,
        ))
    }
}

pub async fn load_fleet_snapshot(graphql: &GraphqlEndpoint) -> Result<FleetSnapshot> {
    let generated_at = Utc::now();
    let access = ConfigAccess::Graphql(graphql.clone());
    let envelope = access
        .transact_readonly("views.http.fleet", |txn| {
            Box::pin(async move {
                let nodes = txn
                    .read_view(&gents_documents::views::config::VisibleNodes::new())
                    .await?;
                if nodes.is_empty() {
                    return Ok::<_, anyhow::Error>(FleetEnvelope {
                        readiness: Vec::new(),
                        requests: Vec::new(),
                    });
                }
                let node_dids = nodes
                    .into_iter()
                    .map(|node| node.document.node_did)
                    .collect::<Vec<_>>();
                let (readiness, requests) = txn
                    .read_views(&(
                        FleetReadinessView {
                            node_dids: &node_dids,
                        },
                        FleetActiveRequestsView {
                            node_dids: &node_dids,
                        },
                    ))
                    .await?;
                Ok::<_, anyhow::Error>(FleetEnvelope {
                    readiness,
                    requests,
                })
            })
        })
        .await?;
    Ok(build_fleet_snapshot(generated_at, envelope))
}

fn build_fleet_snapshot(generated_at: DateTime<Utc>, envelope: FleetEnvelope) -> FleetSnapshot {
    let mut counts = BTreeMap::<String, (i64, i64)>::new();
    for request in &envelope.requests {
        let node_did = request
            .node_did
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string();
        if node_did.is_empty() {
            continue;
        }
        let entry = counts.entry(node_did).or_default();
        // A request parked for its backend, or resuming from it, still holds
        // its session's head: it is active work, not an idle node.
        match request.lifecycle_state {
            Some(state) if state.is_unsettled_execution() => entry.0 += 1,
            Some(RequestLifecycleState::Pending) => entry.1 += 1,
            _ => {}
        }
    }

    let agents = envelope
        .readiness
        .into_iter()
        .filter_map(|readiness| {
            let node_did = readiness.node_did.trim().to_string();
            if node_did.is_empty() {
                return None;
            }
            let (active, pending) = counts.get(&node_did).copied().unwrap_or_default();
            let process_state = decode_node_readiness_snapshot(&readiness, &node_did)
                .map(|snapshot| snapshot.process_state.as_str().to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            Some(FleetAgent {
                process_state,
                last_seen: readiness.updated_at.trim().to_string(),
                node_did,
                active,
                pending,
            })
        })
        .collect();

    FleetSnapshot {
        generated_at: generated_at.to_rfc3339(),
        agents,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Every unsettled execution is active work: a node whose only request
    /// is parked for its backend does not report zero.
    #[test]
    fn parked_and_resuming_requests_count_as_active() {
        let request = |id: &str, node: &str, state: &str| json!({"request_id": id, "node_did": node, "lifecycle_state": state});
        let readiness = |node: &str| json!({"node_did": node, "snapshot_json": "{}", "updated_at": "2026-11-11T00:00:00Z"});
        let envelope = serde_json::from_value::<FleetEnvelope>(json!({
            "NodeReadiness": [readiness("did:key:parked"), readiness("did:key:busy")],
            "AgentRequest": [
                request("r1", "did:key:parked", "waitingForBackend"),
                request("r2", "did:key:busy", "claimed"),
                request("r3", "did:key:busy", "processing"),
                request("r4", "did:key:busy", "resumingBackend"),
                request("r5", "did:key:busy", "pending"),
            ],
        }))
        .unwrap();
        let snapshot = build_fleet_snapshot(Utc::now(), envelope);
        let counts: Vec<_> = snapshot
            .agents
            .iter()
            .map(|agent| (agent.node_did.as_str(), agent.active, agent.pending))
            .collect();
        assert_eq!(
            counts,
            [("did:key:parked", 1, 0), ("did:key:busy", 3, 1)],
            "{snapshot:?}"
        );
    }

    async fn spawn_fleet_wire_server(
        nodes: serde_json::Value,
        readiness: serde_json::Value,
        requests: serde_json::Value,
    ) -> (
        GraphqlEndpoint,
        std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        tokio_util::task::AbortOnDropHandle<()>,
        tempfile::TempDir,
    ) {
        use axum::{routing::post, Json, Router};
        use gents_store::identity::{KeyIdentity, NodeIdentity as _};
        use std::sync::{Arc, Mutex};

        let recorded = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let recorded_state = recorded.clone();
        let router = Router::new()
            .route(
                "/api/v0/tx",
                post(|| async { Json(serde_json::json!({ "id": "wire" })) }),
            )
            .route(
                "/api/v0/tx/{id}",
                post(|| async { Json(serde_json::json!({})) })
                    .delete(|| async { Json(serde_json::json!({})) }),
            )
            .route(
                "/api/v0/graphql",
                post(move |Json(body): Json<serde_json::Value>| {
                    let recorded = recorded_state.clone();
                    let nodes = nodes.clone();
                    let readiness = readiness.clone();
                    let requests = requests.clone();
                    async move {
                        recorded.lock().unwrap().push(body.clone());
                        let query = body["query"].as_str().unwrap_or_default();
                        let mut data = serde_json::Map::new();
                        if query.contains("Node(") || query.contains("Node {") {
                            data.insert("view_0".to_string(), nodes);
                        } else {
                            data.insert("view_0".to_string(), readiness);
                            data.insert("view_1".to_string(), requests);
                        }
                        Json(serde_json::json!({ "data": data }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
        let server = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        }));
        let dir = tempfile::tempdir().unwrap();
        let reader_did = KeyIdentity::load_or_create(dir.path().join("reader.key"), None)
            .unwrap()
            .did()
            .to_owned();
        let graphql = GraphqlEndpoint::with_authenticated_delegation(
            endpoint,
            "Bearer fixture",
            reader_did.parse().unwrap(),
        )
        .unwrap();
        (graphql, recorded, server, dir)
    }

    #[tokio::test]
    async fn empty_visible_nodes_skips_readiness_and_request_queries() {
        let (graphql, recorded, _server, _dir) =
            spawn_fleet_wire_server(json!([]), json!([]), json!([])).await;

        let snapshot = load_fleet_snapshot(&graphql).await.unwrap();
        assert!(snapshot.agents.is_empty());
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0]["query"].as_str().unwrap().contains("Node"));
    }

    #[tokio::test]
    async fn multi_node_fleet_batches_into_single_read_views_request() {
        let nodes = json!([
            { "_docID": "doc-node-alpha", "node_did": "did:key:alpha", "display_name": "alpha" },
            { "_docID": "doc-node-beta", "node_did": "did:key:beta", "display_name": "beta" },
        ]);
        let readiness = json!([
            { "node_did": "did:key:alpha", "snapshot_json": "{}", "updated_at": "2026-11-11T00:00:00Z" },
            { "node_did": "did:key:beta", "snapshot_json": "{}", "updated_at": "2026-11-11T00:00:01Z" },
        ]);
        let requests = json!([
            { "node_did": "did:key:alpha", "lifecycle_state": "processing" },
            { "node_did": "did:key:alpha", "lifecycle_state": "pending" },
            { "node_did": "did:key:beta", "lifecycle_state": "waitingForBackend" },
        ]);
        let (graphql, recorded, _server, _dir) =
            spawn_fleet_wire_server(nodes, readiness, requests).await;

        let snapshot = load_fleet_snapshot(&graphql).await.unwrap();
        let summary = snapshot
            .agents
            .iter()
            .map(|agent| (agent.node_did.as_str(), agent.active, agent.pending))
            .collect::<Vec<_>>();
        assert_eq!(summary, [("did:key:alpha", 1, 1), ("did:key:beta", 1, 0)]);

        let recorded = recorded.lock().unwrap();
        assert_eq!(
            recorded.len(),
            2,
            "expected VisibleNodes + 1 batched read_views"
        );
        let batched_query = recorded[1]["query"].as_str().unwrap();
        assert!(batched_query.contains("view_0: NodeReadiness("));
        assert!(batched_query.contains("view_1: AgentRequest("));
        assert!(batched_query.contains("order: {node_did: ASC}"));
        assert!(!batched_query.contains("request_id"));
        assert!(!batched_query.contains("content"));
    }
}
