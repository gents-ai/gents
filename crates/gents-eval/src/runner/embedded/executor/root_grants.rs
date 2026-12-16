//! The evaluator is the trial's User. Only a User grants an Agent reader on a
//! published WorkspaceRoot (`workspace_roots.reader_manager`), and an Agent
//! created during the trial with host tools stays demoted until one does. Before
//! each stage the evaluator therefore grants the trial root to this trial's
//! Agents that the runtime demoted for their tool surface, as a User does after
//! a config receipt's `host_root_access` names that step, and waits for them to
//! become ready.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gents_protocol::document_query::{fields, Filter, Query, Selection};
use gents_protocol::node_readiness::{
    decode_node_readiness_snapshot, AgentReadinessState, AgentReadinessUnavailableReason,
    NodeReadinessSnapshot,
};
use gents_protocol::row::NodeReadinessRow;
use gents_store::config_client::ConfigAccess;

use super::scope::{resolve_trial_agents, TrialScopeHandle};
use super::POLL;

const READMISSION_WINDOW: Duration = Duration::from_secs(30);

/// This trial's Agents waiting for the trial root: demoted for a root they
/// cannot read — either an unadmitted tool surface in general, or the specific
/// missing `reader` this trial grants — belonging to `trial_agents`, and not
/// yet granted by this trial.
fn awaiting_root(
    snapshot: &NodeReadinessSnapshot,
    trial_agents: &BTreeSet<String>,
    granted: &BTreeSet<String>,
) -> Vec<String> {
    snapshot
        .agents
        .iter()
        .filter(|agent| {
            agent.state == AgentReadinessState::Unavailable
                && matches!(
                    agent.reason,
                    Some(
                        AgentReadinessUnavailableReason::ToolSurfaceUnavailable
                            | AgentReadinessUnavailableReason::WorkspaceRootReaderMissing
                    )
                )
                && trial_agents.contains(&agent.agent_did)
                && !granted.contains(&agent.agent_did)
        })
        .map(|agent| agent.agent_did.clone())
        .collect()
}

async fn fetch_readiness_snapshot(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Option<NodeReadinessSnapshot>> {
    use fields::node_readiness;
    let query = Query::select(
        Selection::doc_id()
            .field(node_readiness::NODE_DID)
            .field(node_readiness::NODE_DOC_ID)
            .field(node_readiness::PARENT_LINKED)
            .field(node_readiness::SNAPSHOT_JSON)
            .field(node_readiness::UPDATED_AT),
    )
    .filter(Filter::eq(node_readiness::NODE_DID, node_did))
    .limit(1)
    .render();
    let response = access.read(&query).await?;
    let Some(row_value) = response
        .get("data")
        .and_then(|data| data.get("NodeReadiness"))
        .and_then(serde_json::Value::as_array)
        .and_then(|rows| rows.first())
    else {
        return Ok(None);
    };
    let row: NodeReadinessRow =
        serde_json::from_value(row_value.clone()).context("decoding NodeReadiness row")?;
    let snapshot = decode_node_readiness_snapshot(&row, node_did)
        .map_err(|reason| anyhow::anyhow!("invalid NodeReadiness snapshot: {reason:?}"))?;
    Ok(Some(snapshot))
}

pub(super) async fn grant_pending_root_readers(
    access: &ConfigAccess,
    scope: &TrialScopeHandle,
    workspace: &Path,
    granted: &mut BTreeSet<String>,
) -> Result<()> {
    grant_pending_root_readers_within(access, scope, workspace, granted, READMISSION_WINDOW).await
}

pub(super) async fn grant_pending_root_readers_within(
    access: &ConfigAccess,
    scope: &TrialScopeHandle,
    workspace: &Path,
    granted: &mut BTreeSet<String>,
    readmission_window: Duration,
) -> Result<()> {
    let current = scope.snapshot();
    let Some(snapshot) = fetch_readiness_snapshot(access, &current.node_did).await? else {
        return Ok(());
    };
    let trial_agents = resolve_trial_agents(access, &current).await?;
    let pending = awaiting_root(&snapshot, &trial_agents, granted);
    if pending.is_empty() {
        return Ok(());
    }
    let root = workspace
        .to_str()
        .with_context(|| format!("{} is not UTF-8", workspace.display()))?;
    for agent_did in &pending {
        gents_session::surface_root::root_publication::grant_workspace_root_reader(
            access, root, agent_did,
        )
        .await
        .with_context(|| format!("the trial User granting {agent_did} the trial root"))?;
        granted.insert(agent_did.clone());
        scope.record_agent(agent_did);
    }
    let started = Instant::now();
    while started.elapsed() < readmission_window {
        let ready = fetch_readiness_snapshot(access, &current.node_did)
            .await?
            .is_some_and(|snapshot| {
                pending.iter().all(|agent_did| {
                    snapshot.agents.iter().any(|agent| {
                        &agent.agent_did == agent_did && agent.state == AgentReadinessState::Ready
                    })
                })
            });
        if ready {
            return Ok(());
        }
        nuclei::time::sleep(POLL).await;
    }
    if !readmission_window.is_zero() {
        tracing::warn!(agents = ?pending, "granted Agents stayed unavailable; their tool surface fails for another reason");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::node_readiness::{AgentReadinessEntry, NODE_READINESS_FORMAT_VERSION};

    #[test]
    fn only_this_trials_tool_surface_demotions_not_yet_granted_await_the_root() {
        let entry = |agent_did: &str, state, reason| AgentReadinessEntry {
            agent_did: agent_did.to_owned(),
            state,
            reason,
            effective_inference: None,
        };
        let snapshot = NodeReadinessSnapshot {
            format_version: NODE_READINESS_FORMAT_VERSION,
            process_state: gents_protocol::node_readiness::NodeReadinessProcessState::Ready,
            active_generation: 2,
            router_generation: 2,
            default_agent_did: "engineer".to_owned(),
            agents: vec![
                entry("engineer", AgentReadinessState::Ready, None),
                entry(
                    "scout",
                    AgentReadinessState::Unavailable,
                    Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable),
                ),
                entry(
                    "granted",
                    AgentReadinessState::Unavailable,
                    Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable),
                ),
                entry(
                    "reader-missing",
                    AgentReadinessState::Unavailable,
                    Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
                ),
                entry(
                    "foreign-agent",
                    AgentReadinessState::Unavailable,
                    Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
                ),
                entry(
                    "disabled",
                    AgentReadinessState::Unavailable,
                    Some(AgentReadinessUnavailableReason::AgentDisabled),
                ),
            ],
            router_failed: false,
        };
        let trial_agents = BTreeSet::from([
            "engineer".to_owned(),
            "scout".to_owned(),
            "granted".to_owned(),
            "reader-missing".to_owned(),
            "disabled".to_owned(),
        ]);
        let granted = BTreeSet::from(["granted".to_owned()]);
        assert_eq!(
            awaiting_root(&snapshot, &trial_agents, &granted),
            vec!["scout".to_owned(), "reader-missing".to_owned()],
            "only this trial's agents awaiting the workspace root are granted; foreign unavailable agents are excluded"
        );
    }
}
