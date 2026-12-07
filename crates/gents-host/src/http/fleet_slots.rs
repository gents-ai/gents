use gents_store::config_client::GraphqlEndpoint;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use chrono::{DateTime, Utc};
use gents_documents::inference_backend::UNKNOWN_PROBE_STATUS;
use gents_inference::admission::call_state_holds_backend_slot;
use gents_protocol::row::{
    project_node_readiness_summary, AgentReadinessState, AgentRequestRow, NodeReadinessRow,
    ProjectedNodeReadinessSummary,
};

use gents_toolcalls::call::lifecycle::deadline_is_expired;
use serde::{Deserialize, Serialize};

use gents_store::config_client::ConfigAccess;

const SNAPSHOT_SOURCE: &str = "graphql.derived_admission_state";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetSlotSnapshot {
    pub generated_at: String,
    pub source: String,
    pub totals: FleetSlotTotals,
    pub expired: FleetExpiredCounts,
    pub agents: Vec<FleetAgentSlotUsage>,
    pub backends: Vec<FleetBackendAdmissionCounters>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetSlotTotals {
    pub assigned: i64,
    pub available: i64,
    pub max: i64,
    pub queued: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetExpiredCounts {
    pub processing_requests: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetAgentSlotUsage {
    pub agent_did: String,
    pub node_did: String,
    pub backend_id: String,
    pub configured: bool,
    pub enabled: bool,
    pub backend_available: bool,
    pub assigned: i64,
    pub available: i64,
    pub max: i64,
    pub queued: i64,
    pub expired_processing: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetBackendAdmissionCounters {
    pub backend_id: String,
    pub node_did: String,
    pub configured: bool,
    pub enabled: bool,
    pub probe_status: String,
    /// Last reported semantic readiness, not current peer connectivity.
    pub accepting_admission: bool,
    pub running: i64,
    pub queued: i64,
    pub available: i64,
    pub max_concurrent: i64,
    pub max_queue_depth: i64,
}

#[derive(Debug, Deserialize)]
struct FleetSlotQueryEnvelope {
    #[serde(rename = "Agent", default)]
    agents: Vec<AgentRow>,
    #[serde(rename = "InferenceProfile", default)]
    profiles: Vec<InferenceProfileRow>,
    #[serde(rename = "InferenceBackendMetadata", default)]
    backends: Vec<BackendRow>,
    #[serde(rename = "InferenceCall", default)]
    calls: Vec<InferenceCallRow>,
    #[serde(rename = "AgentRequest", default)]
    requests: Vec<AgentRequestRow>,
    #[serde(rename = "NodeReadiness", default)]
    node_readiness: Vec<NodeReadinessRow>,
}

#[derive(Debug, Clone, Deserialize)]
struct AgentRow {
    #[serde(default)]
    agent_did: String,
    #[serde(default)]
    node_did: String,
    #[serde(default)]
    inference_profile_id: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

impl AgentRow {
    fn normalized_agent_did(&self) -> String {
        clean_string(&self.agent_did)
    }

    fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct InferenceProfileRow {
    #[serde(default)]
    profile_id: String,
    #[serde(default)]
    node_did: String,
    #[serde(default)]
    backend_id: String,
}

#[derive(Debug, Clone)]
struct ResolvedAgentRow {
    agent_config: AgentRow,
    backend_id: String,
}

impl ResolvedAgentRow {
    fn normalized_backend_id(&self) -> String {
        clean_string(&self.backend_id)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct BackendRow {
    #[serde(default)]
    backend_id: String,
    #[serde(default)]
    node_did: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    max_concurrent: Option<i64>,
    #[serde(default)]
    max_queue_depth: Option<i64>,
    #[serde(default)]
    probe_status: Option<String>,
}

impl BackendRow {
    fn normalized_backend_id(&self) -> String {
        clean_string(&self.backend_id)
    }

    fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }

    /// Runtime-observed `probe_status` for display only.
    fn display_probe_status(&self) -> String {
        let probe_status = clean_optional_string(self.probe_status.as_deref());
        if probe_status.is_empty() {
            UNKNOWN_PROBE_STATUS.to_string()
        } else {
            probe_status
        }
    }

    fn max_concurrent(&self) -> i64 {
        self.max_concurrent.unwrap_or_default().max(0)
    }

    fn max_queue_depth(&self) -> i64 {
        self.max_queue_depth.unwrap_or_default().max(0)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct InferenceCallRow {
    #[serde(default)]
    backend_id: Option<String>,
    #[serde(default)]
    agent_did: Option<String>,
    #[serde(default)]
    node_did: Option<String>,
    #[serde(default)]
    call_state: String,
}

#[derive(Clone, Default)]
struct SlotCounts {
    assigned: i64,
    queued: i64,
    expired_processing: i64,
}

pub async fn load_fleet_slot_snapshot(graphql: &GraphqlEndpoint) -> Result<FleetSlotSnapshot> {
    let generated_at = Utc::now();
    let access = ConfigAccess::Graphql(graphql.clone());
    let envelope = access
        .transact_readonly("views.http.fleet_slots", |txn| {
            Box::pin(async move {
                let nodes = txn
                    .read_view(&gents_documents::views::config::VisibleNodes::new())
                    .await?;
                let mut data = FleetSlotQueryEnvelope {
                    agents: Vec::new(),
                    profiles: Vec::new(),
                    backends: Vec::new(),
                    calls: Vec::new(),
                    requests: Vec::new(),
                    node_readiness: Vec::new(),
                };
                for node in nodes {
                    let node_did = node.document.node_did;
                    let (agents, profiles, readiness, requests, calls) = txn
                        .read_views(&(
                            gents_documents::views::agents::AgentList::new(&node_did),
                            gents_inference::views::profiles::ProfileList::new(&node_did),
                            gents_store::views::runtime::NodeReadinessList::new(&node_did),
                            gents_session::views::requests::RequestRows::new(
                                gents_session::views::transcript::Scope::Node(node_did.clone()),
                            )
                            .processing(),
                            gents_inference::views::activity::InferenceCalls::new(&node_did)
                                .active(),
                        ))
                        .await?;
                    data.agents.extend(agents.into_iter().map(|row| AgentRow {
                        agent_did: row.agent.agent_did,
                        node_did: row.agent.node_did,
                        inference_profile_id: Some(row.agent.inference_profile_id),
                        enabled: Some(row.agent.enabled),
                    }));
                    data.profiles
                        .extend(profiles.into_iter().map(|row| InferenceProfileRow {
                            profile_id: row.profile.profile_id,
                            node_did: row.profile.node_did,
                            backend_id: row.profile.backend_id,
                        }));
                    data.calls
                        .extend(calls.into_iter().map(|row| InferenceCallRow {
                            backend_id: row.backend_id,
                            agent_did: row.agent_did,
                            node_did: Some(row.node_did),
                            call_state: row.call_state,
                        }));
                    data.requests.extend(requests);
                    data.node_readiness.extend(readiness);
                    let backends = gents_inference::views::backends::read_inventory_in_txn(
                        txn,
                        &gents_inference::views::backends::BackendList::new(&node_did),
                    )
                    .await?;
                    data.backends.extend(backends.into_iter().map(|row| {
                        BackendRow {
                            backend_id: row.metadata.backend_id,
                            node_did: row.metadata.node_did,
                            enabled: Some(row.metadata.enabled),
                            max_concurrent: row.metadata.max_concurrent,
                            max_queue_depth: row.metadata.max_queue_depth,
                            probe_status: row
                                .observation
                                .and_then(|observation| observation.probe_status),
                        }
                    }));
                }
                Ok::<_, anyhow::Error>(data)
            })
        })
        .await?;
    Ok(build_fleet_slot_snapshot(generated_at, envelope))
}

fn build_fleet_slot_snapshot(
    generated_at: DateTime<Utc>,
    envelope: FleetSlotQueryEnvelope,
) -> FleetSlotSnapshot {
    let FleetSlotQueryEnvelope {
        agents,
        profiles,
        backends,
        calls,
        requests,
        node_readiness,
    } = envelope;
    let backends = backends
        .into_iter()
        .filter_map(|backend| {
            let node_did = clean_string(&backend.node_did);
            let backend_id = backend.normalized_backend_id();
            (!node_did.is_empty() && !backend_id.is_empty())
                .then_some(((node_did, backend_id), backend))
        })
        .collect::<BTreeMap<_, _>>();

    let profile_backends = profiles
        .into_iter()
        .filter_map(|profile| {
            let node_did = clean_string(&profile.node_did);
            let profile_id = clean_string(&profile.profile_id);
            let backend_id = clean_string(&profile.backend_id);
            (!node_did.is_empty() && !profile_id.is_empty() && !backend_id.is_empty())
                .then_some(((node_did, profile_id), backend_id))
        })
        .collect::<BTreeMap<_, _>>();

    let agents = agents
        .into_iter()
        .filter_map(|agent_config| {
            let node_did = clean_string(&agent_config.node_did);
            let agent_did = agent_config.normalized_agent_did();
            if node_did.is_empty() || agent_did.is_empty() {
                return None;
            }
            let profile_id = clean_optional_string(agent_config.inference_profile_id.as_deref());
            let backend_id = profile_backends
                .get(&(node_did.clone(), profile_id))
                .cloned()
                .unwrap_or_default();
            Some((
                (node_did, agent_did),
                ResolvedAgentRow {
                    agent_config,
                    backend_id,
                },
            ))
        })
        .collect::<BTreeMap<_, _>>();

    let readiness_by_agent = node_readiness
        .into_iter()
        .map(|row| (row.node_did.clone(), row))
        .collect::<BTreeMap<_, _>>();

    let backend_accepting =
        backend_admission_from_readiness(&agents, &readiness_by_agent, generated_at);

    let mut backend_counts = BTreeMap::<(String, String), SlotCounts>::new();
    let mut agent_counts = BTreeMap::<(String, String), SlotCounts>::new();
    let mut active_agent_backends = BTreeMap::<(String, String), String>::new();
    let mut active_backend_ids = BTreeSet::<(String, String)>::new();

    for call in calls {
        let backend_id = clean_optional_string(call.backend_id.as_deref());
        let agent_did = clean_optional_string(call.agent_did.as_deref());
        let node_did = clean_optional_string(call.node_did.as_deref());

        if !node_did.is_empty() && !backend_id.is_empty() {
            let backend_key = (node_did.clone(), backend_id.clone());
            active_backend_ids.insert(backend_key.clone());
            let counts = backend_counts.entry(backend_key).or_default();
            apply_call_state(&call.call_state, counts);
        }
        if !node_did.is_empty() && !agent_did.is_empty() {
            let agent_key = (node_did, agent_did);
            let counts = agent_counts.entry(agent_key.clone()).or_default();
            apply_call_state(&call.call_state, counts);
            active_agent_backends.entry(agent_key).or_insert(backend_id);
        }
    }

    let mut expired = FleetExpiredCounts::default();
    for request in requests {
        if deadline_is_expired(generated_at, request.deadline.as_deref()) {
            expired.processing_requests += 1;
            let node_did = clean_optional_string(request.node_did.as_deref());
            let agent_did = clean_optional_string(request.agent_did.as_deref());
            if !node_did.is_empty() && !agent_did.is_empty() {
                agent_counts
                    .entry((node_did, agent_did))
                    .or_default()
                    .expired_processing += 1;
            }
        }
    }

    let mut backend_ids = backends.keys().cloned().collect::<BTreeSet<_>>();
    backend_ids.extend(active_backend_ids);
    let mut backend_snapshots = Vec::new();
    for (node_did, backend_id) in backend_ids {
        let backend_key = (node_did.clone(), backend_id.clone());
        let configured = backends.get(&backend_key);
        let counts = backend_counts
            .get(&backend_key)
            .cloned()
            .unwrap_or_default();
        let max_concurrent = configured
            .map(BackendRow::max_concurrent)
            .unwrap_or_default();
        let accepting_admission = backend_accepting
            .get(&backend_key)
            .copied()
            .unwrap_or(false);
        backend_snapshots.push(FleetBackendAdmissionCounters {
            backend_id,
            node_did,
            configured: configured.is_some(),
            enabled: configured.map(BackendRow::is_enabled).unwrap_or(false),
            probe_status: configured
                .map(BackendRow::display_probe_status)
                .unwrap_or_else(|| UNKNOWN_PROBE_STATUS.to_string()),
            accepting_admission,
            running: counts.assigned,
            queued: counts.queued,
            available: if accepting_admission {
                max_concurrent.saturating_sub(counts.assigned)
            } else {
                0
            },
            max_concurrent,
            max_queue_depth: configured
                .map(BackendRow::max_queue_depth)
                .unwrap_or_default(),
        });
    }

    let mut agent_dids = agents.keys().cloned().collect::<BTreeSet<_>>();
    agent_dids.extend(active_agent_backends.keys().cloned());
    let mut agent_snapshots = Vec::new();
    for (node_did, agent_did) in agent_dids {
        let agent_key = (node_did.clone(), agent_did.clone());
        let configured = agents.get(&agent_key);
        let active_backend_id = active_agent_backends.get(&agent_key);
        let backend_id = configured
            .map(ResolvedAgentRow::normalized_backend_id)
            .or_else(|| active_backend_id.cloned())
            .unwrap_or_default();
        let counts = agent_counts.get(&agent_key).cloned().unwrap_or_default();
        let backend_key = (node_did.clone(), backend_id.clone());
        let backend = backends.get(&backend_key);
        let max = backend.map(BackendRow::max_concurrent).unwrap_or_default();
        let backend_available = backend_accepting
            .get(&backend_key)
            .copied()
            .unwrap_or(false);
        let enabled = configured
            .map(|row| row.agent_config.is_enabled())
            .unwrap_or(false);
        let backend_running = backend_counts
            .get(&backend_key)
            .map(|counts| counts.assigned)
            .unwrap_or_default();
        agent_snapshots.push(FleetAgentSlotUsage {
            agent_did: agent_did.clone(),
            node_did,
            backend_id,
            configured: configured.is_some(),
            enabled,
            backend_available,
            assigned: counts.assigned,
            available: if enabled && backend_available {
                max.saturating_sub(backend_running)
            } else {
                0
            },
            max,
            queued: counts.queued,
            expired_processing: counts.expired_processing,
        });
    }

    let totals = FleetSlotTotals {
        assigned: backend_snapshots
            .iter()
            .map(|backend| backend.running)
            .sum(),
        available: backend_snapshots
            .iter()
            .map(|backend| backend.available)
            .sum(),
        max: backend_snapshots
            .iter()
            .map(|backend| backend.max_concurrent)
            .sum(),
        queued: backend_snapshots.iter().map(|backend| backend.queued).sum(),
    };

    FleetSlotSnapshot {
        generated_at: generated_at.to_rfc3339(),
        source: SNAPSHOT_SOURCE.to_string(),
        totals,
        expired,
        agents: agent_snapshots,
        backends: backend_snapshots,
    }
}

/// Per-backend "accepting admission" from the readiness rows of agents bound
/// to it, never from `InferenceBackend`'s `enabled`/`probe_status` (measured
/// health stays unpersisted); the runtime's admission owner stays authoritative.
fn backend_admission_from_readiness(
    agents: &BTreeMap<(String, String), ResolvedAgentRow>,
    readiness_by_agent: &BTreeMap<String, NodeReadinessRow>,
    _observed_at: DateTime<Utc>,
) -> BTreeMap<(String, String), bool> {
    let mut accepting = BTreeMap::<(String, String), bool>::new();
    for ((node_did, agent_did), agent_config) in agents {
        let backend_id = agent_config.normalized_backend_id();
        if backend_id.is_empty() {
            continue;
        }
        let readiness_row = readiness_by_agent.get(node_did);
        let projected = project_node_readiness_summary(readiness_row, node_did.as_str());
        let ready = matches!(
            &projected,
            ProjectedNodeReadinessSummary::Observed(summary)
                if summary.snapshot.agents.iter().any(|entry| {
                    &entry.agent_did == agent_did
                        && entry.state == AgentReadinessState::Ready
                })
        );
        let entry = accepting
            .entry((node_did.clone(), backend_id))
            .or_insert(false);
        *entry = *entry || ready;
    }
    accepting
}

fn apply_call_state(call_state: &str, counts: &mut SlotCounts) {
    if call_state_holds_backend_slot(call_state) {
        counts.assigned += 1;
    } else if call_state == "queued" {
        counts.queued += 1;
    }
}

fn clean_optional_string(value: Option<&str>) -> String {
    value.map(clean_string).unwrap_or_default()
}

fn clean_string(value: &str) -> String {
    value.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    use gents_protocol::row::{
        AgentReadinessEntry, NodeReadinessProcessState, NodeReadinessSnapshot,
        NODE_READINESS_FORMAT_VERSION,
    };

    use serde_json::json;

    fn empty_request_row() -> AgentRequestRow {
        serde_json::from_value(json!({ "request_id": "" })).unwrap()
    }

    fn readiness_row(
        node_did: &str,
        default_agent_did: &str,
        ready_agent_dids: &[&str],
        updated_at: &str,
    ) -> NodeReadinessRow {
        NodeReadinessRow {
            node_did: node_did.to_string(),
            snapshot_json: serde_json::to_string(&NodeReadinessSnapshot {
                format_version: NODE_READINESS_FORMAT_VERSION,
                process_state: NodeReadinessProcessState::Ready,
                active_generation: 1,
                router_generation: 1,
                default_agent_did: default_agent_did.to_string(),
                agents: ready_agent_dids
                    .iter()
                    .map(|agent_did| AgentReadinessEntry {
                        agent_did: agent_did.to_string(),
                        state: AgentReadinessState::Ready,
                        reason: None,
                        effective_inference: None,
                    })
                    .collect(),
                router_failed: false,
            })
            .unwrap(),
            updated_at: updated_at.to_string(),
        }
    }

    fn find_backend<'a>(
        snapshot: &'a FleetSlotSnapshot,
        node_did: &str,
        backend_id: &str,
    ) -> &'a FleetBackendAdmissionCounters {
        snapshot
            .backends
            .iter()
            .find(|backend| backend.node_did == node_did && backend.backend_id == backend_id)
            .unwrap()
    }

    fn find_agent<'a>(
        snapshot: &'a FleetSlotSnapshot,
        node_did: &str,
        agent_did: &str,
    ) -> &'a FleetAgentSlotUsage {
        snapshot
            .agents
            .iter()
            .find(|agent_config| {
                agent_config.node_did == node_did && agent_config.agent_did == agent_did
            })
            .unwrap()
    }

    #[test]
    fn snapshot_scopes_same_ids_to_their_owning_agent() {
        let now = DateTime::parse_from_rfc3339("2026-05-20T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let agent_config = |node_did: &str| AgentRow {
            agent_did: "shared-agent".to_string(),
            node_did: node_did.to_string(),
            inference_profile_id: Some("shared-profile".to_string()),
            enabled: Some(true),
        };
        let profile = |node_did: &str| InferenceProfileRow {
            profile_id: "shared-profile".to_string(),
            node_did: node_did.to_string(),
            backend_id: "shared-backend".to_string(),
        };
        let backend = |node_did: &str, max_concurrent| BackendRow {
            backend_id: "shared-backend".to_string(),
            node_did: node_did.to_string(),
            enabled: Some(true),
            max_concurrent: Some(max_concurrent),
            max_queue_depth: Some(4),
            probe_status: Some("healthy".to_string()),
        };
        let call = |node_did: &str, call_state: &str| InferenceCallRow {
            backend_id: Some("shared-backend".to_string()),
            agent_did: Some("shared-agent".to_string()),
            node_did: Some(node_did.to_string()),
            call_state: call_state.to_string(),
        };

        let snapshot = build_fleet_slot_snapshot(
            now,
            FleetSlotQueryEnvelope {
                agents: vec![agent_config("did:test:a"), agent_config("did:test:b")],
                profiles: vec![profile("did:test:a"), profile("did:test:b")],
                backends: vec![backend("did:test:a", 2), backend("did:test:b", 4)],
                calls: vec![call("did:test:a", "running"), call("did:test:b", "queued")],
                requests: vec![
                    AgentRequestRow {
                        node_did: Some("did:test:a".to_string()),
                        agent_did: Some("shared-agent".to_string()),
                        deadline: Some("2026-05-20T11:59:00Z".to_string()),
                        ..empty_request_row()
                    },
                    AgentRequestRow {
                        node_did: Some("did:test:b".to_string()),
                        agent_did: Some("shared-agent".to_string()),
                        deadline: Some("2026-05-20T12:01:00Z".to_string()),
                        ..empty_request_row()
                    },
                ],
                node_readiness: vec![
                    readiness_row(
                        "did:test:a",
                        "shared-agent",
                        &["shared-agent"],
                        "2026-05-20T11:59:50Z",
                    ),
                    readiness_row(
                        "did:test:b",
                        "shared-agent",
                        &["shared-agent"],
                        "2026-05-20T11:59:50Z",
                    ),
                ],
            },
        );

        let backend_a = find_backend(&snapshot, "did:test:a", "shared-backend");
        assert_eq!(backend_a.running, 1);
        assert_eq!(backend_a.queued, 0);
        assert_eq!(backend_a.available, 1);
        assert_eq!(backend_a.max_concurrent, 2);
        let backend_b = find_backend(&snapshot, "did:test:b", "shared-backend");
        assert_eq!(backend_b.running, 0);
        assert_eq!(backend_b.queued, 1);
        assert_eq!(backend_b.available, 4);
        assert_eq!(backend_b.max_concurrent, 4);

        let agent_a = find_agent(&snapshot, "did:test:a", "shared-agent");
        assert_eq!(agent_a.assigned, 1);
        assert_eq!(agent_a.queued, 0);
        assert_eq!(agent_a.expired_processing, 1);
        assert_eq!(agent_a.available, 1);
        let agent_b = find_agent(&snapshot, "did:test:b", "shared-agent");
        assert_eq!(agent_b.assigned, 0);
        assert_eq!(agent_b.queued, 1);
        assert_eq!(agent_b.expired_processing, 0);
        assert_eq!(agent_b.available, 4);

        assert_eq!(snapshot.expired.processing_requests, 1);
        assert_eq!(snapshot.totals.assigned, 1);
        assert_eq!(snapshot.totals.queued, 1);
        assert_eq!(snapshot.totals.available, 5);
        assert_eq!(snapshot.totals.max, 6);
    }
}
