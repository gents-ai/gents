//! Lean `RuntimeState.configurationAdmission`,
//! `RuntimeState.workspaceRootUnavailableAdmission`,
//! `RuntimeState.unassignedAgentAdmission` and `RuntimeState.retriesDeferred`:
//! the router reads the routed generation's selected configuration as its
//! Agent before a claim, and defers a request whose selection or store state
//! that generation no longer holds until a newer generation is active.

use std::sync::Arc;

use anyhow::Result;
use gents_inference::resolved::visibility::ConfigurationVisibilityError;
use gents_inference::resolved::ResolvedConfiguration;
use gents_protocol::row::AgentRequest;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum ConfigurationAdmission {
    Claim,
    AwaitNewerGeneration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum StaleRefusalAdmission {
    Reject,
    AwaitNewerGeneration,
}

pub(in crate::runtime::agent) fn configuration_admission(
    visible: bool,
    versions_current: bool,
) -> ConfigurationAdmission {
    if visible && versions_current {
        ConfigurationAdmission::Claim
    } else {
        ConfigurationAdmission::AwaitNewerGeneration
    }
}

pub(in crate::runtime::agent) fn workspace_root_unavailable_admission(
    revision_current: bool,
) -> StaleRefusalAdmission {
    if revision_current {
        StaleRefusalAdmission::Reject
    } else {
        StaleRefusalAdmission::AwaitNewerGeneration
    }
}

pub(in crate::runtime::agent) fn unassigned_agent_admission(
    enabled_in_store: bool,
) -> StaleRefusalAdmission {
    if enabled_in_store {
        StaleRefusalAdmission::AwaitNewerGeneration
    } else {
        StaleRefusalAdmission::Reject
    }
}

/// Admission requires current composite versions as well as native Agent
/// visibility. Provider-input assembly keeps its admitted configuration and
/// checks visibility without rebinding running work.
pub(in crate::runtime::agent) async fn routed_configuration_admission(
    configuration: Option<&ResolvedConfiguration>,
) -> Result<ConfigurationAdmission, ConfigurationVisibilityError> {
    let (visible, versions_current) = match configuration {
        Some(ResolvedConfiguration::Documents(selection)) => {
            match selection.check_current().await {
                Ok(current) => (true, current),
                Err(ConfigurationVisibilityError::Unavailable) => (false, false),
                Err(error) => return Err(error),
            }
        }
        Some(ResolvedConfiguration::Static) | None => (true, true),
    };
    Ok(configuration_admission(visible, versions_current))
}

/// Before rejecting a request for an Agent marked `WorkspaceRootReaderMissing`
/// in the active snapshot, checks whether `Node.workspace_root_revision` in the
/// store still matches the snapshot's revision. A committed `grant-reader`
/// advances that revision atomically before the control watcher finishes its
/// debounce, so a mismatch defers the request until a newer generation is active.
pub(in crate::runtime::agent) async fn routed_workspace_root_unavailable_admission(
    node: &Arc<defra_node::Node>,
    node_did: &str,
    reader_did: &str,
    snapshot_revision: Option<&str>,
) -> Result<StaleRefusalAdmission> {
    let Ok(reader) = identity::Did::new(reader_did) else {
        return Ok(workspace_root_unavailable_admission(true));
    };
    let access = ConfigAccess::local_as(node.clone(), reader);
    let rendered = {
        use gents_protocol::document_query::{fields::node as fields, Filter, Query, Selection};
        Query::select(Selection::new().field(fields::WORKSPACE_ROOT_REVISION))
            .filter(Filter::eq(fields::NODE_DID, node_did))
            .limit(1)
            .render()
    };
    let live_revision = access
        .transact_readonly("router.workspace_root_revision", |txn| {
            let rendered = &rendered;
            Box::pin(async move {
                let response = txn.run(rendered).await?;
                let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Node");
                Ok::<_, anyhow::Error>(rows.into_iter().next().map(|row| {
                    row.get("workspace_root_revision")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                }))
            })
        })
        .await?;
    let revision_current = match live_revision {
        None => true,
        Some(live) => live.as_deref() == snapshot_revision,
    };
    Ok(workspace_root_unavailable_admission(revision_current))
}

/// Before rejecting a request for an Agent absent from the active snapshot
/// (`Unassigned`), checks whether an enabled `Agent` document for that DID
/// already exists on `node_did` in the store. A committed `agent create` writes
/// the `Agent` before the control watcher finishes its debounce, so a present
/// enabled Agent defers the request until a newer generation is active.
pub(in crate::runtime::agent) async fn routed_unassigned_agent_admission(
    node: &Arc<defra_node::Node>,
    node_did: &str,
    reader_did: &str,
    agent_did: &str,
) -> Result<StaleRefusalAdmission> {
    if gents_protocol::canonical::is_retired_reserved_id(agent_did) {
        return Ok(unassigned_agent_admission(false));
    }
    let Ok(reader) = identity::Did::new(reader_did) else {
        return Ok(unassigned_agent_admission(false));
    };
    let access = ConfigAccess::local_as(node.clone(), reader);
    let enabled_in_store = access
        .transact_readonly("router.unassigned_agent", |txn| {
            Box::pin(async move {
                let Some((_, row)) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Agent,
                    node_did,
                    agent_did,
                )
                .await?
                else {
                    return Ok::<_, anyhow::Error>(false);
                };
                Ok(row
                    .get("enabled")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true))
            })
        })
        .await?;
    Ok(unassigned_agent_admission(enabled_in_store))
}

/// Requests left pending with the generation that routed them. The request
/// watcher's cooldown would hold them for its full interval; the router
/// re-routes them as soon as a newer generation is active.
#[derive(Default)]
pub(in crate::runtime::agent) struct DeferredRequests(Vec<(u64, AgentRequest)>);

impl DeferredRequests {
    pub(in crate::runtime::agent) fn defer(&mut self, generation: u64, request: AgentRequest) {
        self.forget(&request.request_id);
        self.0.push((generation, request));
    }

    pub(in crate::runtime::agent) fn forget(&mut self, request_id: &str) {
        self.0
            .retain(|(_, deferred)| deferred.request_id != request_id);
    }

    pub(in crate::runtime::agent) fn release(&mut self, active: u64) -> Option<AgentRequest> {
        let index = self
            .0
            .iter()
            .position(|(deferred_at, _)| retries_deferred(*deferred_at, active))?;
        Some(self.0.remove(index).1)
    }
}

fn retries_deferred(deferred_at: u64, active: u64) -> bool {
    deferred_at < active
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn configuration_admission_matches_lean() {
        gents_lean_vocab::families::runtime_state_configuration_admission::replay(|i| {
            configuration_admission(i.visible, i.versions_current)
        });
        gents_lean_vocab::families::runtime_state_workspace_root_unavailable_admission::replay(
            |i| workspace_root_unavailable_admission(i.revision_current),
        );
        gents_lean_vocab::families::runtime_state_unassigned_agent_admission::replay(|i| {
            unassigned_agent_admission(i.enabled_in_store)
        });
    }
}
