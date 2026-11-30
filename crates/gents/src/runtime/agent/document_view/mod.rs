mod apply;
mod automation;
mod load;
mod snapshot;

#[cfg(test)]
pub(crate) use apply::apply_control_update;
pub(crate) use apply::{
    control_collection_names, is_relevant_control_collection, trigger_config_changed,
};
#[cfg(test)]
pub(crate) use load::load_document_runtime_view;
pub(crate) use load::load_document_runtime_view_as;
pub(crate) use snapshot::resolve_document_runtime_snapshot_from_view;

use gents_documents::*;
use gents_inference::auth::credential::NodeOAuthAccounts;
use rapidhash::RapidHashMap;

#[derive(Debug, Clone)]
pub(crate) struct DocumentRecord<T> {
    pub(crate) version: Option<String>,
    pub(crate) doc_id: String,
    pub(crate) value: T,
}

#[derive(Debug, Clone)]
pub(crate) struct DocumentRuntimeView {
    pub(crate) node: DocumentRecord<Node>,
    /// Absent selects no default.
    pub(crate) default_selection: Option<DocumentRecord<DefaultAgentSelection>>,
    pub(crate) agents: RapidHashMap<String, DocumentRecord<Agent>>,
    pub(crate) contexts: RapidHashMap<String, DocumentRecord<AgentContext>>,
    pub(crate) compactions: RapidHashMap<String, DocumentRecord<CompactionConfig>>,
    pub(crate) tools: RapidHashMap<String, DocumentRecord<Tools>>,
    pub(crate) agent_targets: RapidHashMap<String, DocumentRecord<AgentTargetDocument>>,
    pub(crate) skills: RapidHashMap<String, DocumentRecord<SkillDocument>>,
    pub(crate) datastore_tool_surfaces:
        RapidHashMap<String, DocumentRecord<DatastoreToolSurfaceDocument>>,
    pub(crate) inference_profiles: RapidHashMap<String, DocumentRecord<InferenceProfile>>,
    pub(crate) inference_sampling: RapidHashMap<String, DocumentRecord<InferenceSampling>>,
    pub(crate) inference_execution: RapidHashMap<String, DocumentRecord<InferenceExecution>>,
    pub(crate) inference_retry_policies: RapidHashMap<String, DocumentRecord<InferenceRetryPolicy>>,
    pub(crate) backends: RapidHashMap<String, DocumentRecord<InferenceBackend>>,
    pub(crate) tasks: RapidHashMap<String, DocumentRecord<Task>>,
    pub(crate) schedules: RapidHashMap<String, DocumentRecord<Schedule>>,
    pub(crate) triggers: RapidHashMap<String, DocumentRecord<Trigger>>,
    pub(crate) event_sources: RapidHashMap<String, DocumentRecord<EventSource>>,
    pub(crate) tool_services: RapidHashMap<String, DocumentRecord<ToolServiceRegistry>>,
    pub(crate) backend_observations: RapidHashMap<String, InferenceBackendObservation>,
    pub(crate) unknown_kind_backends: RapidHashMap<String, String>,
    pub(crate) oauth_accounts: NodeOAuthAccounts,
    pub(crate) placement_floors: gents_store::config_client::placement_fence::PlacementFloors,
    pub(crate) placement_bodies: gents_store::config_client::body_verification::PlacementBodies,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlUpdateOutcome {
    Irrelevant,
    FullReload,
}

impl DocumentRuntimeView {
    pub(crate) fn default_agent_did(&self) -> Option<&str> {
        self.default_selection
            .as_ref()
            .and_then(|record| record.value.selected())
    }

    pub(super) fn resolves_oauth_credential(
        &self,
        provider: &str,
        pick: gents_inference::auth::credential::AccountPick<'_>,
    ) -> bool {
        self.oauth_accounts
            .resolves(&self.node.value.node_did, provider, pick)
    }

    /// The enabled accounts a backend rotates, as credential ids in rotation
    /// order; empty unless the backend rotates an account pool. The runtime's
    /// pool build resolves the same rows.
    pub(super) fn oauth_pool_ids(&self, backend: &InferenceBackend) -> Vec<String> {
        if !matches!(backend.auth, BackendAuth::NodeOAuthPool { .. }) {
            return Vec::new();
        }
        self.oauth_accounts.pool_ids(
            &self.node.value.node_did,
            gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER,
        )
    }

    pub(crate) fn placement_basis(
        &self,
    ) -> gents_store::config_client::placement_fence::PlacementBasis {
        gents_store::config_client::placement_fence::PlacementBasis {
            floors: self.placement_floors.clone(),
            agent_documents: self
                .agents
                .iter()
                .map(|(agent_did, record)| (agent_did.clone(), record.doc_id.clone()))
                .collect(),
        }
    }

    pub(crate) fn has_unresolved_agent_references(&self) -> bool {
        !self.pending_visibility_details().is_empty()
    }

    pub(crate) fn pending_visibility_details(&self) -> Vec<String> {
        let mut details = Vec::new();
        if let Some(id) = self.default_agent_did() {
            if !self.agents.contains_key(id) {
                details.push(format!(
                    "principal {} references missing default agent {id}",
                    self.node.value.node_did
                ));
            }
        }
        for record in self.agents.values() {
            snapshot::collect_unresolved_behavior_references(self, &record.value, &mut details);
        }
        details.sort();
        details
    }
}

#[cfg(test)]
mod account_event_tests;
#[cfg(test)]
mod tests;

pub(crate) fn merge_surface_tools(
    tools: &Tools,
    view: &DocumentRuntimeView,
) -> anyhow::Result<gents_documents::MergedSurfaceTools> {
    gents_documents::merge_datastore_tool_surfaces(
        tools,
        view.datastore_tool_surfaces
            .values()
            .map(|record| &record.value),
    )
}
