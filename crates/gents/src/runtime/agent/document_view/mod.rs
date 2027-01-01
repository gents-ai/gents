mod admission;
#[cfg(test)]
mod admission_tests;
mod apply;
mod automation;
mod load;
mod snapshot;

#[cfg(test)]
pub(crate) use apply::apply_control_update;
pub(crate) use apply::{
    control_collection_names, is_relevant_control_collection, observation_config_changed,
    trigger_config_changed,
};
#[cfg(test)]
pub(crate) use load::load_document_runtime_view;
pub(crate) use load::load_document_runtime_view_as;
pub(crate) use snapshot::resolve_document_runtime_snapshot_from_view;

use gents_documents::*;
use gents_inference::auth::credential::NodeOAuthAccounts;
use rapidhash::{RapidHashMap, RapidHashSet};

#[derive(Debug, Clone)]
pub(crate) struct DocumentRecord<T> {
    pub(crate) version: Option<String>,
    pub(crate) doc_id: String,
    pub(crate) tenant_id: String,
    pub(crate) value: T,
}

/// Configuration map keyed by `(tenant_id, logical_id)` so distinct tenants
/// (and the hosting node `tenant_id = ""`) never collide when reusing the same
/// logical IDs (`default`, `engineer`, etc.).
#[derive(Debug, Clone)]
pub(crate) struct TenantScopedMap<T>(RapidHashMap<(String, String), DocumentRecord<T>>);

impl<T> Default for TenantScopedMap<T> {
    fn default() -> Self {
        Self(RapidHashMap::default())
    }
}

impl<T> TenantScopedMap<T> {
    pub(crate) fn new() -> Self {
        Self(RapidHashMap::default())
    }

    pub(crate) fn get_for_tenant(&self, tenant_id: &str, id: &str) -> Option<&DocumentRecord<T>> {
        self.0.get(&(tenant_id.to_owned(), id.to_owned()))
    }

    #[cfg(test)]
    pub(crate) fn get(&self, id: &str) -> Option<&DocumentRecord<T>> {
        self.get_for_tenant(gents_store::identity::DEFAULT_TENANT_ID, id)
    }

    #[cfg(test)]
    pub(crate) fn contains_key(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    pub(crate) fn insert_scoped(
        &mut self,
        tenant_id: String,
        id: String,
        record: DocumentRecord<T>,
    ) -> Option<DocumentRecord<T>> {
        self.0.insert((tenant_id, id), record)
    }

    #[cfg(test)]
    pub(crate) fn insert(
        &mut self,
        id: String,
        record: DocumentRecord<T>,
    ) -> Option<DocumentRecord<T>> {
        let tenant_id = record.tenant_id.clone();
        self.0.insert((tenant_id, id), record)
    }

    pub(crate) fn remove_scoped(&mut self, tenant_id: &str, id: &str) -> Option<DocumentRecord<T>> {
        self.0.remove(&(tenant_id.to_owned(), id.to_owned()))
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &DocumentRecord<T>> {
        self.0.values()
    }

    pub(crate) fn values_for_tenant<'a>(
        &'a self,
        tenant_id: &'a str,
    ) -> impl Iterator<Item = &'a DocumentRecord<T>> {
        self.0
            .iter()
            .filter(move |((t, _), _)| t == tenant_id)
            .map(|(_, record)| record)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&(String, String), &DocumentRecord<T>)> {
        self.0.iter()
    }

    pub(crate) fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&str, &mut DocumentRecord<T>) -> bool,
    {
        self.0.retain(|(_, id), record| predicate(id, record));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
impl<T> std::ops::Index<&str> for TenantScopedMap<T> {
    type Output = DocumentRecord<T>;

    fn index(&self, id: &str) -> &Self::Output {
        self.get_for_tenant(gents_store::identity::DEFAULT_TENANT_ID, id)
            .expect("node-tier document present in TenantScopedMap")
    }
}

#[cfg(test)]
impl<T> std::ops::Index<&String> for TenantScopedMap<T> {
    type Output = DocumentRecord<T>;

    fn index(&self, id: &String) -> &Self::Output {
        &self[id.as_str()]
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DocumentRuntimeView {
    pub(crate) node: DocumentRecord<Node>,
    pub(crate) workspace_root_revision: Option<String>,
    /// Absent selects no default (node-tier `tenant_id = ""` only).
    pub(crate) default_selection: Option<DocumentRecord<DefaultAgentSelection>>,
    pub(crate) agents: RapidHashMap<String, DocumentRecord<Agent>>,
    pub(crate) contexts: TenantScopedMap<AgentContext>,
    pub(crate) compactions: TenantScopedMap<CompactionConfig>,
    pub(crate) tools: TenantScopedMap<Tools>,
    pub(crate) agent_targets: TenantScopedMap<AgentTargetDocument>,
    pub(crate) skills: TenantScopedMap<SkillDocument>,
    pub(crate) datastore_tool_surfaces: TenantScopedMap<DatastoreToolSurfaceDocument>,
    pub(crate) inference_profiles: TenantScopedMap<InferenceProfile>,
    pub(crate) inference_sampling: TenantScopedMap<InferenceSampling>,
    pub(crate) inference_execution: TenantScopedMap<InferenceExecution>,
    pub(crate) inference_retry_policies: TenantScopedMap<InferenceRetryPolicy>,
    pub(crate) backends: RapidHashMap<String, DocumentRecord<InferenceBackend>>,
    pub(crate) tasks: TenantScopedMap<Task>,
    pub(crate) schedules: TenantScopedMap<Schedule>,
    pub(crate) triggers: TenantScopedMap<Trigger>,
    pub(crate) event_sources: TenantScopedMap<EventSource>,
    pub(crate) tool_services: RapidHashMap<String, DocumentRecord<ToolServiceRegistry>>,
    pub(crate) backend_observations: RapidHashMap<String, InferenceBackendObservation>,
    /// Backends left out because their observation is unreadable.
    pub(crate) unobservable_backends: RapidHashMap<String, DocumentRecord<InferenceBackend>>,
    /// Metadata documents of contained backends, loaded or left out.
    pub(crate) contained_backends: RapidHashSet<String>,
    pub(crate) unknown_kind_backends: RapidHashMap<String, String>,
    pub(crate) oauth_accounts: NodeOAuthAccounts,
    pub(crate) has_oauth_broker: bool,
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
            snapshot::collect_unresolved_behavior_references(
                self,
                &record.tenant_id,
                &record.value,
                &mut details,
            );
        }
        details.sort();
        details
    }
}

#[cfg(test)]
mod account_event_tests;
#[cfg(test)]
mod session_filing_tests;
#[cfg(test)]
mod tests;

pub(crate) fn merge_surface_tools(
    tools: &Tools,
    tenant_id: &str,
    view: &DocumentRuntimeView,
) -> anyhow::Result<gents_documents::MergedSurfaceTools> {
    gents_documents::merge_datastore_tool_surfaces(
        tools,
        view.datastore_tool_surfaces
            .values_for_tenant(tenant_id)
            .map(|record| &record.value),
    )
}
