use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
#[cfg(any(test, feature = "test-fixtures"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use acp::{NodePermission, Subject, ZanzibarStore};
use db::{Error, Result};
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use storage::namespace::Namespace;

use super::tool_projection_index::{
    IndexedAgent, IndexedContext, IndexedSurface, IndexedTools, ToolProjectionIndex,
};

const PERMISSIONS: &[NodePermission] = &[
    NodePermission::CollectionGet,
    NodePermission::CollectionPatch,
    NodePermission::CollectionTruncate,
    NodePermission::MigrationSet,
    NodePermission::ViewAdd,
    NodePermission::LensCreate,
    NodePermission::DocumentRead,
    NodePermission::DocumentUpdate,
    NodePermission::DocumentDelete,
    NodePermission::DacRelationAdd,
    NodePermission::DacRelationDelete,
];

/// Collection class for tool-permission projection dispatch (Lean
/// `Identity.KeyedProjection.MutationCollection`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MutationCollection {
    Agent,
    AgentContext,
    Tools,
    DatastoreToolSurface,
    Other,
}

impl MutationCollection {
    pub(crate) fn from_name(collection: &str) -> Self {
        match collection {
            "Agent" => Self::Agent,
            "AgentContext" => Self::AgentContext,
            "Tools" => Self::Tools,
            "DatastoreToolSurface" => Self::DatastoreToolSurface,
            _ => Self::Other,
        }
    }
}

/// Dispatch decision for one `project(collection, doc_id)` callback (Lean
/// `Identity.KeyedProjection.ProjectionMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProjectionMode {
    Skip,
    FullReconcile,
    KeyedAgent,
    KeyedAgentContext,
    KeyedTools,
    KeyedDatastoreToolSurface,
}

/// NAC source-projection authority of the transaction running
/// `ToolPermissionProjection` (Lean
/// `Identity.KeyedProjection.ProjectionActorAuthority`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProjectionActorAuthority {
    Actorless,
    UnauthorizedActor,
    NacAuthorizedActor,
}

impl ProjectionActorAuthority {
    pub(crate) fn can_project_nac(self) -> bool {
        matches!(self, Self::NacAuthorizedActor)
    }
}

/// Whether a single Agent's NAC source-edge mutations apply inline inside the
/// mutating actor's transaction or defer to hosting runtime-node reconciliation
/// (Lean `Identity.KeyedProjection.AgentProjectionDispatch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentProjectionDispatch {
    ApplyInline,
    DeferToRuntimeNode,
}

/// Choose inline vs runtime-node-deferred NAC projection for one Agent (Lean
/// `Identity.KeyedProjection.agentProjectionDispatch`).
pub(crate) fn agent_projection_dispatch(
    tenant_scoped: bool,
    actor: ProjectionActorAuthority,
) -> AgentProjectionDispatch {
    if tenant_scoped && !actor.can_project_nac() {
        AgentProjectionDispatch::DeferToRuntimeNode
    } else {
        AgentProjectionDispatch::ApplyInline
    }
}

/// Choose whether full reconciliation defers sweeping unwanted NAC sources and
/// rebuilding the projection index, recording `deferred/full` for hosting
/// runtime-node reconciliation instead (Lean
/// `Identity.KeyedProjection.fullReconcileDefers`).
pub(crate) fn full_reconcile_defers(
    actor: ProjectionActorAuthority,
    has_tenant_agent: bool,
    has_prior_deferred: bool,
) -> bool {
    !actor.can_project_nac() && (has_tenant_agent || has_prior_deferred)
}

/// Choose whether `project(collection, doc_id)` skips, runs full reconciliation,
/// or updates only the Agents reachable from `doc_id` (Lean
/// `Identity.KeyedProjection.projectionMode`).
pub(crate) fn projection_mode(
    collection: MutationCollection,
    has_doc_id: bool,
    index_ready: bool,
) -> ProjectionMode {
    match collection {
        MutationCollection::Other => ProjectionMode::Skip,
        _ if !has_doc_id || !index_ready => ProjectionMode::FullReconcile,
        MutationCollection::Agent => ProjectionMode::KeyedAgent,
        MutationCollection::AgentContext => ProjectionMode::KeyedAgentContext,
        MutationCollection::Tools => ProjectionMode::KeyedTools,
        MutationCollection::DatastoreToolSurface => ProjectionMode::KeyedDatastoreToolSurface,
    }
}

fn permission_from_wire(name: &str) -> Option<NodePermission> {
    PERMISSIONS
        .iter()
        .copied()
        .find(|permission| permission.as_str() == name)
}

struct SourceChange<'a> {
    permission: NodePermission,
    parent: Option<&'a str>,
    subject_kind: &'a str,
    subject: &'a str,
    delete: bool,
}

fn change_object_and_subject(change: &SourceChange<'_>) -> Result<(String, &'static str, Subject)> {
    let object = change
        .parent
        .map(super::plugin_delete_source::object)
        .unwrap_or_else(|| acp::NODE_OBJECT_ID.to_owned());
    let relation = change.permission.as_str();
    let subject = match change.subject_kind {
        "source" => Subject::entity_set(
            acp::NODE_RESOURCE_NAME,
            super::plugin_delete_source::object(change.subject),
            relation,
        ),
        "actor" => Subject::Entity(
            identity::Did::new(change.subject).map_err(|error| Error::Other(error.to_string()))?,
        ),
        _ => return Err(Error::Other("invalid permission source subject".into())),
    };
    Ok((object, relation, subject))
}

struct SubjectCache<'a> {
    store: &'a acp::zanzibar::store::TransactionZanzibarStore,
    subjects: RapidHashMap<(String, &'static str), RapidHashSet<Subject>>,
    #[cfg(any(test, feature = "test-fixtures"))]
    node_reads: &'a AtomicUsize,
    #[cfg(any(test, feature = "test-fixtures"))]
    total_reads: &'a AtomicUsize,
}

impl<'a> SubjectCache<'a> {
    fn new(
        store: &'a acp::zanzibar::store::TransactionZanzibarStore,
        #[cfg(any(test, feature = "test-fixtures"))] node_reads: &'a AtomicUsize,
        #[cfg(any(test, feature = "test-fixtures"))] total_reads: &'a AtomicUsize,
    ) -> Self {
        Self {
            store,
            subjects: RapidHashMap::default(),
            #[cfg(any(test, feature = "test-fixtures"))]
            node_reads,
            #[cfg(any(test, feature = "test-fixtures"))]
            total_reads,
        }
    }

    async fn subjects(
        &mut self,
        object: &str,
        relation: &'static str,
    ) -> Result<&RapidHashSet<Subject>> {
        let key = (object.to_owned(), relation);
        if !self.subjects.contains_key(&key) {
            #[cfg(any(test, feature = "test-fixtures"))]
            {
                self.total_reads.fetch_add(1, Ordering::Relaxed);
                if object == acp::NODE_OBJECT_ID {
                    self.node_reads.fetch_add(1, Ordering::Relaxed);
                }
            }
            let fetched = self
                .store
                .get_relation_subjects(
                    acp::NODE_POLICY_ID,
                    acp::NODE_RESOURCE_NAME,
                    object,
                    relation,
                )
                .await
                .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?
                .into_iter()
                .collect::<RapidHashSet<_>>();
            self.subjects.insert(key.clone(), fetched);
        }
        Ok(self
            .subjects
            .get(&key)
            .expect("subject cache entry inserted"))
    }

    fn update_cached_subject(
        &mut self,
        object: String,
        relation: &'static str,
        subject: Subject,
        delete: bool,
    ) {
        if let Some(cached) = self.subjects.get_mut(&(object, relation)) {
            if delete {
                cached.remove(&subject);
            } else {
                cached.insert(subject);
            }
        }
    }

    async fn apply_change(
        &mut self,
        ctx: &db::DocumentMutationContext<'_>,
        change: SourceChange<'_>,
    ) -> Result<()> {
        let (object, relation, subject) = change_object_and_subject(&change)?;
        let present = self.subjects(&object, relation).await?.contains(&subject);
        if present != change.delete {
            return Ok(());
        }
        ctx.change_source_permission(
            change.permission,
            change.parent,
            change.subject_kind,
            change.subject,
            change.delete,
        )
        .await?;
        self.update_cached_subject(object, relation, subject, change.delete);
        Ok(())
    }
}

/// Point-lookup Zanzibar verifier for keyed updates: uses O(1) `has_relationship`
/// instead of scanning every subject on `NODE_OBJECT_ID`.
struct PointSubjectCache<'a> {
    store: &'a acp::zanzibar::store::TransactionZanzibarStore,
    known: RapidHashMap<(String, &'static str, Subject), bool>,
    active_roots: RapidHashMap<String, bool>,
    plugin_index_object: String,
    #[cfg(any(test, feature = "test-fixtures"))]
    total_reads: &'a AtomicUsize,
}

impl<'a> PointSubjectCache<'a> {
    fn new(
        store: &'a acp::zanzibar::store::TransactionZanzibarStore,
        node: &str,
        #[cfg(any(test, feature = "test-fixtures"))] total_reads: &'a AtomicUsize,
    ) -> Self {
        Self {
            store,
            known: RapidHashMap::default(),
            active_roots: RapidHashMap::default(),
            plugin_index_object: super::plugin_delete_source::object(
                &super::plugin_delete_source::index(node),
            ),
            #[cfg(any(test, feature = "test-fixtures"))]
            total_reads,
        }
    }

    async fn has(
        &mut self,
        object: &str,
        relation: &'static str,
        subject: &Subject,
    ) -> Result<bool> {
        let key = (object.to_owned(), relation, subject.clone());
        if let Some(&present) = self.known.get(&key) {
            return Ok(present);
        }
        #[cfg(any(test, feature = "test-fixtures"))]
        self.total_reads.fetch_add(1, Ordering::Relaxed);
        let present = self
            .store
            .has_relationship(
                acp::NODE_POLICY_ID,
                acp::NODE_RESOURCE_NAME,
                object,
                relation,
                subject,
            )
            .await
            .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?;
        self.known.insert(key, present);
        Ok(present)
    }

    async fn is_plugin_root_active(&mut self, root: &str) -> Result<bool> {
        if let Some(&active) = self.active_roots.get(root) {
            return Ok(active);
        }
        let relation = NodePermission::DocumentDelete.as_str();
        let root_subject = Subject::entity_set(
            acp::NODE_RESOURCE_NAME,
            super::plugin_delete_source::object(root),
            relation,
        );
        let indexed = self
            .has(&self.plugin_index_object.clone(), relation, &root_subject)
            .await?;
        let active = indexed
            && self
                .has(acp::NODE_OBJECT_ID, relation, &root_subject)
                .await?;
        self.active_roots.insert(root.to_owned(), active);
        Ok(active)
    }

    async fn apply_change(
        &mut self,
        ctx: &db::DocumentMutationContext<'_>,
        change: SourceChange<'_>,
    ) -> Result<()> {
        let (object, relation, subject) = change_object_and_subject(&change)?;
        let present = self.has(&object, relation, &subject).await?;
        if present != change.delete {
            return Ok(());
        }
        ctx.change_source_permission(
            change.permission,
            change.parent,
            change.subject_kind,
            change.subject,
            change.delete,
        )
        .await?;
        self.known
            .insert((object, relation, subject), !change.delete);
        Ok(())
    }
}

#[derive(Default)]
struct EvaluatedTools {
    operations: Vec<super::ProjectedOperationSource>,
    plugins: Vec<super::ProjectedPluginRef>,
}

struct EvaluatedAgent {
    agent_did: String,
    context_id: Option<String>,
    tool_sources: BTreeSet<(String, String)>,
    plugin_members: BTreeSet<(String, String)>,
    tenant_scoped: bool,
}

#[derive(Default)]
struct KeyedChanges {
    tool_adds: Vec<(NodePermission, String, String)>,
    tool_removes: Vec<(NodePermission, String)>,
    plugin_adds: Vec<(String, String, String)>,
    plugin_removes: Vec<(String, String, String)>,
}

struct KeyedDocCache {
    contexts: RapidHashMap<(String, String), Option<(String, serde_json::Value)>>,
    tools: RapidHashMap<(String, String), Option<(String, serde_json::Value)>>,
    surfaces: RapidHashMap<String, Option<serde_json::Value>>,
    evaluated_tools: RapidHashMap<String, Option<EvaluatedTools>>,
}

impl KeyedDocCache {
    fn new() -> Self {
        Self {
            contexts: RapidHashMap::default(),
            tools: RapidHashMap::default(),
            surfaces: RapidHashMap::default(),
            evaluated_tools: RapidHashMap::default(),
        }
    }
}

use super::tenant_projection::{is_tenant_bounded_agent_row, tenant_bounded_operation_allowed};

pub struct ToolPermissionProjection {
    node: identity::Did,
    runtime_proof: Option<crate::identity::RuntimeAgentProof>,
    policy: Arc<dyn super::ToolSourcePolicy>,
    index: ToolProjectionIndex,
    #[cfg(any(test, feature = "test-fixtures"))]
    zanzibar_node_reads: AtomicUsize,
    #[cfg(any(test, feature = "test-fixtures"))]
    zanzibar_total_reads: AtomicUsize,
    #[cfg(any(test, feature = "test-fixtures"))]
    agent_evaluations: AtomicUsize,
    #[cfg(any(test, feature = "test-fixtures"))]
    touched_agent_docs: std::sync::Mutex<BTreeSet<String>>,
}

impl ToolPermissionProjection {
    pub fn new(
        runtime: Arc<dyn crate::identity::NodeIdentity>,
        policy: Arc<dyn super::ToolSourcePolicy>,
    ) -> std::result::Result<Self, identity::Error> {
        let node = identity::Did::new(runtime.did())?;
        let index = ToolProjectionIndex::new(node.as_str());
        let runtime_proof = crate::identity::RuntimeAgentProof::of(runtime.as_ref());
        Ok(Self {
            node,
            runtime_proof,
            policy,
            index,
            #[cfg(any(test, feature = "test-fixtures"))]
            zanzibar_node_reads: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-fixtures"))]
            zanzibar_total_reads: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-fixtures"))]
            agent_evaluations: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-fixtures"))]
            touched_agent_docs: std::sync::Mutex::new(BTreeSet::new()),
        })
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn zanzibar_read_counts(&self) -> (usize, usize) {
        (
            self.zanzibar_node_reads.load(Ordering::Relaxed),
            self.zanzibar_total_reads.load(Ordering::Relaxed),
        )
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn reset_zanzibar_read_counts(&self) {
        self.zanzibar_node_reads.store(0, Ordering::Relaxed);
        self.zanzibar_total_reads.store(0, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn agent_evaluation_count(&self) -> usize {
        self.agent_evaluations.load(Ordering::Relaxed)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn reset_agent_evaluation_count(&self) {
        self.agent_evaluations.store(0, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn touched_agent_docs(&self) -> BTreeSet<String> {
        self.touched_agent_docs
            .lock()
            .expect("touched_agent_docs lock")
            .clone()
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn reset_touched_agent_docs(&self) {
        self.touched_agent_docs
            .lock()
            .expect("touched_agent_docs lock")
            .clear();
    }

    pub(super) fn node(&self) -> &identity::Did {
        &self.node
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn source_prefix(&self) -> String {
        self.prefix()
    }

    fn prefix(&self) -> String {
        source_prefix(self.node.as_str())
    }

    fn source(&self, tools: &str, context: &str, agent: &str, purpose: &str) -> String {
        tool_source(self.node.as_str(), tools, context, agent, purpose)
    }

    fn derives_agent(&self, agent: &str, nonce: &str) -> bool {
        let binding = gents_protocol::agent_identity::AgentIdentityBinding {
            agent_did: agent.to_owned(),
            creation_nonce: nonce.to_owned(),
        };
        let derived = self
            .runtime_proof
            .as_ref()
            .is_some_and(|proof| proof.derives(&binding));
        if !derived {
            tracing::warn!(
                agent_did = agent,
                "unmanaged Agent identity cannot receive tool permissions"
            );
        }
        derived
    }

    fn evaluate_tools_value(
        &self,
        tool_value: &serde_json::Value,
        surfaces: &[serde_json::Value],
    ) -> Option<EvaluatedTools> {
        let operations = self
            .policy
            .node_operation_sources(tool_value, surfaces)
            .ok()?;
        let plugins = self.policy.plugin_refs(tool_value).unwrap_or_default();
        Some(EvaluatedTools {
            operations,
            plugins,
        })
    }

    fn build_evaluated_agent(
        &self,
        agent_doc: &str,
        value: &serde_json::Value,
        tenant_bounded: bool,
        resolved_tools: Option<(&str, &str, &EvaluatedTools)>,
    ) -> Option<EvaluatedAgent> {
        #[cfg(any(test, feature = "test-fixtures"))]
        self.agent_evaluations.fetch_add(1, Ordering::Relaxed);
        let node = self.node.as_str();
        if !is_live_agent_on_node(value, node) {
            return None;
        }
        let agent = field(value, "agent_did")?;
        let nonce = field(value, "creation_nonce")?;
        if !self.derives_agent(agent, nonce) {
            return None;
        }
        let mut tool_sources = BTreeSet::new();
        for set in
            crate::identity::GrantSet::for_recipient(crate::identity::Recipient::Agent).projected
        {
            let source = self.source(agent_doc, "", agent, set.name());
            for permission in set.permissions() {
                tool_sources.insert((permission.as_str().to_owned(), source.clone()));
            }
        }
        let context_id = field(value, "context_id").map(str::to_owned);
        let mut plugin_members = BTreeSet::new();
        // The baseline follows the live Agent alone (Lean
        // `Identity.GrantSets.baselineWanted`); a Context is optional.
        if let Some((context_doc, tools_doc, evaluated)) = resolved_tools {
            if !tenant_bounded {
                for plugin in &evaluated.plugins {
                    let root = super::plugin_delete_source::root(
                        node,
                        &plugin.plugin,
                        plugin.digest.as_deref(),
                    );
                    let member = super::plugin_delete_source::member(
                        node,
                        &root,
                        tools_doc,
                        context_doc,
                        agent,
                    );
                    plugin_members.insert((root, member));
                }
            }
            for operation in &evaluated.operations {
                if tenant_bounded && !tenant_bounded_operation_allowed(operation) {
                    continue;
                }
                let source = self.source(tools_doc, context_doc, agent, operation.purpose);
                tool_sources.insert((operation.permission.as_str().to_owned(), source));
            }
        }
        Some(EvaluatedAgent {
            agent_did: agent.to_owned(),
            context_id,
            tool_sources,
            plugin_members,
            tenant_scoped: is_tenant_bounded_agent_row(value),
        })
    }

    pub(super) async fn reconcile_installed(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        installed: &[super::ProjectedPlugin],
    ) -> Result<()> {
        let store = Arc::new(acp::zanzibar::store::TransactionZanzibarStore::new(
            ctx.view.sibling(Namespace::Acpstore),
        ));
        let mut cache = SubjectCache::new(
            &store,
            #[cfg(any(test, feature = "test-fixtures"))]
            &self.zanzibar_node_reads,
            #[cfg(any(test, feature = "test-fixtures"))]
            &self.zanzibar_total_reads,
        );
        let permission = NodePermission::DocumentDelete;
        let node = self.node.as_str();
        let index = super::plugin_delete_source::index(node);
        let mut wanted = BTreeSet::new();
        for plugin in installed {
            if plugin.deletes {
                wanted.insert(super::plugin_delete_source::root(
                    node,
                    &plugin.coordinate,
                    None,
                ));
                wanted.insert(super::plugin_delete_source::root(
                    node,
                    &plugin.coordinate,
                    Some(&plugin.digest),
                ));
            }
        }
        let indexed = cache
            .subjects(
                &super::plugin_delete_source::object(&index),
                permission.as_str(),
            )
            .await?
            .clone();
        for subject in indexed {
            if let Subject::EntitySet {
                resource,
                object_id,
                relation,
            } = subject
            {
                if resource == acp::NODE_RESOURCE_NAME && relation == permission.as_str() {
                    if let Some(root) = decode_source(&object_id).filter(|root| {
                        root.starts_with(&super::plugin_delete_source::root_prefix(node))
                    }) {
                        if !wanted.contains(&root) {
                            cache
                                .apply_change(
                                    ctx,
                                    SourceChange {
                                        permission,
                                        parent: None,
                                        subject_kind: "source",
                                        subject: &root,
                                        delete: true,
                                    },
                                )
                                .await?;
                        }
                    }
                }
            }
        }
        for root in wanted {
            cache
                .apply_change(
                    ctx,
                    SourceChange {
                        permission,
                        parent: Some(&index),
                        subject_kind: "source",
                        subject: &root,
                        delete: false,
                    },
                )
                .await?;
            cache
                .apply_change(
                    ctx,
                    SourceChange {
                        permission,
                        parent: None,
                        subject_kind: "source",
                        subject: &root,
                        delete: false,
                    },
                )
                .await?;
        }
        Ok(())
    }

    /// Keyed projection entry point for one document mutation (Lean
    /// `Identity.KeyedProjection.projectionMode` and
    /// `keyed_projection_equals_full_projection`).
    pub(super) async fn project(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        collection: &str,
        doc_id: &str,
    ) -> Result<()> {
        let kind = MutationCollection::from_name(collection);
        if kind == MutationCollection::Other {
            return Ok(());
        }
        let system = ctx.view.sibling(Namespace::Systemstore);
        let ready = self.index.is_ready(&system).await?;
        match projection_mode(kind, !doc_id.is_empty(), ready) {
            ProjectionMode::Skip => Ok(()),
            ProjectionMode::FullReconcile => self.update(ctx).await,
            ProjectionMode::KeyedAgent => {
                let affected = BTreeSet::from([doc_id.to_owned()]);
                self.reconcile_affected_agents(ctx, &system, &affected)
                    .await
            }
            ProjectionMode::KeyedAgentContext => {
                self.project_agent_context(ctx, &system, doc_id).await
            }
            ProjectionMode::KeyedTools => self.project_tools(ctx, &system, doc_id).await,
            ProjectionMode::KeyedDatastoreToolSurface => {
                self.project_surface(ctx, &system, doc_id).await
            }
        }
    }

    async fn project_agent_context(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        system: &db::DocumentMutationView,
        doc_id: &str,
    ) -> Result<()> {
        let node = self.node.as_str();
        let prior = self.index.read_context(system, doc_id).await?;
        let next = load_document(ctx.view, system, "AgentContext", doc_id)
            .await?
            .and_then(|(_, value)| {
                if field(&value, "node_did") != Some(node) {
                    return None;
                }
                let context_id = field(&value, "context_id")?.to_owned();
                let tools_id = self.policy.selected_tools(node, &value);
                Some(IndexedContext {
                    context_id,
                    tools_id,
                })
            });
        let mut affected_cids = BTreeSet::new();
        if let Some(entry) = &prior {
            affected_cids.insert(entry.context_id.clone());
        }
        if let Some(entry) = &next {
            affected_cids.insert(entry.context_id.clone());
        }
        self.index
            .replace_context(system, doc_id, prior.as_ref(), next.as_ref())
            .await?;
        let affected_agents = self.agents_for_context_ids(system, &affected_cids).await?;
        self.reconcile_affected_agents(ctx, system, &affected_agents)
            .await
    }

    async fn project_tools(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        system: &db::DocumentMutationView,
        doc_id: &str,
    ) -> Result<()> {
        let node = self.node.as_str();
        let prior = self.index.read_tools(system, doc_id).await?;
        let next = load_document(ctx.view, system, "Tools", doc_id)
            .await?
            .and_then(|(_, value)| {
                if field(&value, "node_did") != Some(node) {
                    return None;
                }
                let tools_id = field(&value, "tools_id")?.to_owned();
                let surface_ids = self.policy.selected_surfaces(node, &value);
                Some(IndexedTools {
                    tools_id,
                    surface_ids,
                })
            });
        let mut affected_tids = BTreeSet::new();
        if let Some(entry) = &prior {
            affected_tids.insert(entry.tools_id.clone());
        }
        if let Some(entry) = &next {
            affected_tids.insert(entry.tools_id.clone());
        }
        self.index
            .replace_tools(system, doc_id, prior.as_ref(), next.as_ref())
            .await?;
        let affected_agents = self.agents_for_tools_ids(system, &affected_tids).await?;
        self.reconcile_affected_agents(ctx, system, &affected_agents)
            .await
    }

    async fn project_surface(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        system: &db::DocumentMutationView,
        doc_id: &str,
    ) -> Result<()> {
        let node = self.node.as_str();
        let prior = self.index.read_surface(system, doc_id).await?;
        let next = load_document(ctx.view, system, "DatastoreToolSurface", doc_id)
            .await?
            .and_then(|(_, value)| {
                if field(&value, "node_did") != Some(node) {
                    return None;
                }
                let surface_id = field(&value, "surface_id")?.to_owned();
                Some(IndexedSurface { surface_id })
            });
        let mut affected_sids = BTreeSet::new();
        if let Some(entry) = &prior {
            affected_sids.insert(entry.surface_id.clone());
        }
        if let Some(entry) = &next {
            affected_sids.insert(entry.surface_id.clone());
        }
        self.index
            .replace_surface(system, doc_id, prior.as_ref(), next.as_ref())
            .await?;
        if affected_sids.is_empty() {
            return Ok(());
        }
        let mut affected_tools_docs = self.index.wildcard_tools(system).await?;
        for sid in &affected_sids {
            affected_tools_docs.extend(self.index.tools_for_surface(system, sid).await?);
        }
        let mut affected_tids = BTreeSet::new();
        for tools_doc in &affected_tools_docs {
            if let Some(entry) = self.index.read_tools(system, tools_doc).await? {
                affected_tids.insert(entry.tools_id);
            }
        }
        let affected_agents = self.agents_for_tools_ids(system, &affected_tids).await?;
        self.reconcile_affected_agents(ctx, system, &affected_agents)
            .await
    }

    async fn agents_for_context_ids(
        &self,
        system: &db::DocumentMutationView,
        context_ids: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        let mut agents = BTreeSet::new();
        for cid in context_ids {
            agents.extend(self.index.agents_for_context(system, cid).await?);
        }
        Ok(agents)
    }

    async fn agents_for_tools_ids(
        &self,
        system: &db::DocumentMutationView,
        tools_ids: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        let mut context_ids = BTreeSet::new();
        for tid in tools_ids {
            for context_doc in self.index.contexts_for_tools(system, tid).await? {
                if let Some(entry) = self.index.read_context(system, &context_doc).await? {
                    context_ids.insert(entry.context_id);
                }
            }
        }
        self.agents_for_context_ids(system, &context_ids).await
    }

    async fn agent_is_tenant_bounded_acp(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        system: &db::DocumentMutationView,
        store: &acp::zanzibar::store::TransactionZanzibarStore,
        agent_doc: &str,
        value: &serde_json::Value,
    ) -> Result<bool> {
        if is_tenant_bounded_agent_row(value) {
            return Ok(true);
        }
        let Some(agent_collection) =
            db::collection::loader::load_collection_from_systemstore(system, "Agent").await?
        else {
            return Ok(true);
        };
        let Some(policy) = agent_collection.schema().policy.as_ref() else {
            return Ok(true);
        };
        if !ctx.document_acp.supports_transactions() {
            return self
                .agent_is_tenant_bounded_remote_acp(ctx, store, &policy.id, agent_doc, value)
                .await;
        }
        let tenant_parents = store
            .get_relation_subjects(&policy.id, "agents", agent_doc, "tenant_parent")
            .await
            .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?;
        if !tenant_parents.is_empty() {
            return Ok(true);
        }
        let owners = store
            .get_relation_subjects(&policy.id, "agents", agent_doc, "owner")
            .await
            .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?;
        if owners.is_empty() {
            return Ok(true);
        }
        if owners
            .iter()
            .any(|owner| matches!(owner, Subject::Entity(did) if *did == self.node))
        {
            return Ok(false);
        }
        let Some(node_doc) = self.hosting_node_doc_id(ctx.view).await? else {
            return Ok(true);
        };
        let mut node_admins = store
            .get_relation_subjects(&policy.id, "nodes", &node_doc, "owner")
            .await
            .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?
            .into_iter()
            .collect::<RapidHashSet<_>>();
        for admin in store
            .get_relation_subjects(&policy.id, "nodes", &node_doc, "administrator")
            .await
            .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?
        {
            node_admins.insert(admin);
        }
        let owner_is_node_admin = owners.iter().any(|owner| node_admins.contains(owner));
        Ok(!owner_is_node_admin)
    }

    async fn hosting_node_doc_id(&self, view: &db::DocumentMutationView) -> Result<Option<String>> {
        for doc in documents(view, "Node").await? {
            let (doc_id, row_val) = row(doc)?;
            if field(&row_val, "node_did") == Some(self.node.as_str()) {
                return Ok(Some(doc_id));
            }
        }
        Ok(None)
    }

    async fn agent_is_tenant_bounded_remote_acp(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        store: &acp::zanzibar::store::TransactionZanzibarStore,
        policy_id: &str,
        agent_doc: &str,
        value: &serde_json::Value,
    ) -> Result<bool> {
        if !tenant_key(value).is_empty() {
            return Ok(true);
        }
        let Some(owner) = ctx.projected_owner(policy_id, "agents", agent_doc).await? else {
            return Ok(true);
        };
        let canonical_owner = ctx.document_acp.canonical_actor(&owner);
        if canonical_owner == ctx.document_acp.canonical_actor(&self.node) {
            return Ok(false);
        }
        let Some(node_doc) = self.hosting_node_doc_id(ctx.view).await? else {
            return Ok(true);
        };
        if let Some(node_owner) = ctx.projected_owner(policy_id, "nodes", &node_doc).await? {
            if canonical_owner == ctx.document_acp.canonical_actor(&node_owner) {
                return Ok(false);
            }
        }
        // Only the Node's own native owner or HouseholdOwner (`admin`) is
        // unbounded on remote ACP when `reconcile_document_projector` runs
        // actorless as `self.node`; `PolicyDelegate` (`NacRelationAdd`/
        // `NacRelationDelete`) never lifts the tenant ceiling.
        let native_admin = self.actor_is_native_node_admin(store, &owner).await?;
        Ok(!native_admin)
    }

    async fn resolve_context_cached(
        &self,
        view: &db::DocumentMutationView,
        system: &db::DocumentMutationView,
        cache: &mut KeyedDocCache,
        tenant_id: &str,
        context_id: &str,
    ) -> Result<Option<(String, serde_json::Value)>> {
        let key = (tenant_id.to_owned(), context_id.to_owned());
        if let Some(entry) = cache.contexts.get(&key) {
            return Ok(entry.clone());
        }
        let node = self.node.as_str();
        let mut resolved = None;
        for doc_id in self.index.context_docs_for_id(system, context_id).await? {
            if let Some((id, value)) = load_document(view, system, "AgentContext", &doc_id).await? {
                if field(&value, "node_did") == Some(node)
                    && tenant_key(&value) == tenant_id
                    && field(&value, "context_id") == Some(context_id)
                {
                    resolved = Some((id, value));
                }
            }
        }
        cache.contexts.insert(key, resolved.clone());
        Ok(resolved)
    }

    async fn resolve_tools_cached(
        &self,
        view: &db::DocumentMutationView,
        system: &db::DocumentMutationView,
        cache: &mut KeyedDocCache,
        tenant_id: &str,
        tools_id: &str,
    ) -> Result<Option<(String, serde_json::Value)>> {
        let key = (tenant_id.to_owned(), tools_id.to_owned());
        if let Some(entry) = cache.tools.get(&key) {
            return Ok(entry.clone());
        }
        let node = self.node.as_str();
        let mut resolved = None;
        for doc_id in self.index.tools_docs_for_id(system, tools_id).await? {
            if let Some((id, value)) = load_document(view, system, "Tools", &doc_id).await? {
                if field(&value, "node_did") == Some(node)
                    && tenant_key(&value) == tenant_id
                    && field(&value, "tools_id") == Some(tools_id)
                {
                    resolved = Some((id, value));
                }
            }
        }
        cache.tools.insert(key, resolved.clone());
        Ok(resolved)
    }

    async fn load_surfaces_for_tools(
        &self,
        view: &db::DocumentMutationView,
        system: &db::DocumentMutationView,
        cache: &mut KeyedDocCache,
        tenant_id: &str,
        tool_value: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>> {
        let node = self.node.as_str();
        let doc_ids = match self.policy.selected_surfaces(node, tool_value) {
            Some(ids) if ids.is_empty() => return Ok(Vec::new()),
            Some(ids) => {
                let mut docs = BTreeSet::new();
                for sid in ids {
                    docs.extend(self.index.surface_docs_for_id(system, &sid).await?);
                }
                docs
            }
            None => self.index.all_surface_docs(system).await?,
        };
        let mut surfaces = Vec::with_capacity(doc_ids.len());
        for doc_id in doc_ids {
            let value = if let Some(cached) = cache.surfaces.get(&doc_id) {
                cached.clone()
            } else {
                let loaded = load_document(view, system, "DatastoreToolSurface", &doc_id)
                    .await?
                    .map(|(_, value)| value)
                    .filter(|value| field(value, "node_did") == Some(node));
                cache.surfaces.insert(doc_id, loaded.clone());
                loaded
            };
            if let Some(value) = value {
                if tenant_key(&value) == tenant_id {
                    surfaces.push(value);
                }
            }
        }
        Ok(surfaces)
    }

    async fn actor_is_native_node_admin(
        &self,
        store: &acp::zanzibar::store::TransactionZanzibarStore,
        actor: &identity::Did,
    ) -> Result<bool> {
        let subject = Subject::Entity(actor.clone());
        for relation in [acp::nac::OWNER_RELATION, acp::nac::ADMIN_RELATION] {
            if store
                .has_relationship(
                    acp::NODE_POLICY_ID,
                    acp::NODE_RESOURCE_NAME,
                    acp::NODE_OBJECT_ID,
                    relation,
                    &subject,
                )
                .await
                .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn actor_has_nac_authority(
        &self,
        store: &acp::zanzibar::store::TransactionZanzibarStore,
        actor: &identity::Did,
    ) -> Result<bool> {
        if self.actor_is_native_node_admin(store, actor).await? {
            return Ok(true);
        }
        let subject = Subject::Entity(actor.clone());
        let has_add = store
            .has_relationship(
                acp::NODE_POLICY_ID,
                acp::NODE_RESOURCE_NAME,
                acp::NODE_OBJECT_ID,
                NodePermission::NacRelationAdd.as_str(),
                &subject,
            )
            .await
            .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))?;
        if !has_add {
            return Ok(false);
        }
        store
            .has_relationship(
                acp::NODE_POLICY_ID,
                acp::NODE_RESOURCE_NAME,
                acp::NODE_OBJECT_ID,
                NodePermission::NacRelationDelete.as_str(),
                &subject,
            )
            .await
            .map_err(|error| Error::DocumentAcp(acp::Error::Scope(error)))
    }

    async fn projection_actor_authority(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        store: &acp::zanzibar::store::TransactionZanzibarStore,
    ) -> Result<ProjectionActorAuthority> {
        let Some(actor_str) = ctx.view.projection_actor() else {
            return Ok(ProjectionActorAuthority::Actorless);
        };
        if actor_str == self.node.as_str() {
            return Ok(ProjectionActorAuthority::NacAuthorizedActor);
        }
        let Ok(actor_did) = identity::Did::new(actor_str) else {
            return Ok(ProjectionActorAuthority::UnauthorizedActor);
        };
        Ok(if self.actor_has_nac_authority(store, &actor_did).await? {
            ProjectionActorAuthority::NacAuthorizedActor
        } else {
            ProjectionActorAuthority::UnauthorizedActor
        })
    }

    async fn evaluate_agent_keyed(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        system: &db::DocumentMutationView,
        store: &acp::zanzibar::store::TransactionZanzibarStore,
        cache: &mut KeyedDocCache,
        agent_doc: &str,
    ) -> Result<(Option<EvaluatedAgent>, Option<bool>)> {
        let view = ctx.view;
        let Some((_, value)) = load_document(view, system, "Agent", agent_doc).await? else {
            return Ok((None, None));
        };
        let tenant_scoped = is_tenant_bounded_agent_row(&value);
        let tenant_bounded = self
            .agent_is_tenant_bounded_acp(ctx, system, store, agent_doc, &value)
            .await?;
        let node = self.node.as_str();
        if !is_live_agent_on_node(&value, node) {
            return Ok((
                self.build_evaluated_agent(agent_doc, &value, tenant_bounded, None),
                Some(tenant_scoped),
            ));
        }
        let agent_tenant = tenant_key(&value);
        let resolved_ids = match field(&value, "context_id") {
            Some(context_id) => {
                match self
                    .resolve_context_cached(view, system, cache, &agent_tenant, context_id)
                    .await?
                {
                    Some((context_doc, context_value)) => {
                        match self.policy.selected_tools(node, &context_value) {
                            Some(tools_id) => {
                                match self
                                    .resolve_tools_cached(
                                        view,
                                        system,
                                        cache,
                                        &agent_tenant,
                                        &tools_id,
                                    )
                                    .await?
                                {
                                    Some((tools_doc, tools_value)) => {
                                        if !cache.evaluated_tools.contains_key(&tools_doc) {
                                            let surfaces = self
                                                .load_surfaces_for_tools(
                                                    view,
                                                    system,
                                                    cache,
                                                    &agent_tenant,
                                                    &tools_value,
                                                )
                                                .await?;
                                            let evaluated =
                                                self.evaluate_tools_value(&tools_value, &surfaces);
                                            cache
                                                .evaluated_tools
                                                .insert(tools_doc.clone(), evaluated);
                                        }
                                        Some((context_doc, tools_doc))
                                    }
                                    None => None,
                                }
                            }
                            None => None,
                        }
                    }
                    None => None,
                }
            }
            None => None,
        };
        let resolved = resolved_ids.as_ref().and_then(|(context_doc, tools_doc)| {
            cache
                .evaluated_tools
                .get(tools_doc)
                .and_then(Option::as_ref)
                .map(|evaluated| (context_doc.as_str(), tools_doc.as_str(), evaluated))
        });
        Ok((
            self.build_evaluated_agent(agent_doc, &value, tenant_bounded, resolved),
            Some(tenant_scoped),
        ))
    }

    async fn reconcile_affected_agents(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        system: &db::DocumentMutationView,
        affected_agents: &BTreeSet<String>,
    ) -> Result<()> {
        if affected_agents.is_empty() {
            return Ok(());
        }
        #[cfg(any(test, feature = "test-fixtures"))]
        self.touched_agent_docs
            .lock()
            .expect("touched_agent_docs lock")
            .extend(affected_agents.iter().cloned());
        let store = Arc::new(acp::zanzibar::store::TransactionZanzibarStore::new(
            ctx.view.sibling(Namespace::Acpstore),
        ));
        let actor_authority = self.projection_actor_authority(ctx, &store).await?;
        let mut verifier = PointSubjectCache::new(
            &store,
            self.node.as_str(),
            #[cfg(any(test, feature = "test-fixtures"))]
            &self.zanzibar_total_reads,
        );
        let mut docs = KeyedDocCache::new();
        let mut changes = KeyedChanges::default();
        for agent_doc in affected_agents {
            let prior = self.index.read_agent(system, agent_doc).await?;
            let (next_eval, doc_tenant_bounded) = self
                .evaluate_agent_keyed(ctx, system, &store, &mut docs, agent_doc)
                .await?;
            let tenant_scoped = doc_tenant_bounded
                .unwrap_or_else(|| prior.as_ref().is_some_and(|entry| entry.tenant_scoped));
            if agent_projection_dispatch(tenant_scoped, actor_authority)
                == AgentProjectionDispatch::DeferToRuntimeNode
            {
                // Tenant-scoped actors and actorless projections hold no NAC
                // relation-mutation authority; durably record the deferred
                // agent in Systemstore while keeping the index reflecting actual
                // NAC state so runtime-node reconciliation converges cleanly.
                self.index.mark_deferred_agent(system, agent_doc).await?;
                continue;
            }
            let next_indexed = match next_eval {
                Some(evaluated) => {
                    let mut active_plugins = Vec::new();
                    for (root, member) in evaluated.plugin_members {
                        if verifier.is_plugin_root_active(&root).await? {
                            active_plugins.push((root, member));
                        }
                    }
                    Some(IndexedAgent {
                        agent_did: evaluated.agent_did,
                        context_id: evaluated.context_id,
                        tool_sources: evaluated.tool_sources.into_iter().collect(),
                        plugin_members: active_plugins,
                        tenant_scoped: evaluated.tenant_scoped,
                    })
                }
                None => None,
            };
            collect_agent_diff(prior.as_ref(), next_indexed.as_ref(), &mut changes)?;
            self.index
                .replace_agent(system, agent_doc, prior.as_ref(), next_indexed.as_ref())
                .await?;
            self.index.clear_deferred_agent(system, agent_doc).await?;
        }
        apply_keyed_changes(ctx, &mut verifier, changes).await
    }

    /// Reconcile a host source change (plugin delete root update or runtime-node
    /// deferred tenant projection). When the index is ready, no full rebuild was
    /// deferred, and active plugin delete roots are unchanged, reconciles ONLY
    /// the durably recorded deferred tenant agents in O(k) instead of scanning
    /// every tenant on the node.
    pub(super) async fn reconcile_source_change(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
    ) -> Result<()> {
        let system = ctx.view.sibling(Namespace::Systemstore);
        if self.index.is_ready(&system).await? && !self.index.has_deferred_full(&system).await? {
            let deferred_agents = self.index.deferred_agents(&system).await?;
            if !deferred_agents.is_empty() {
                if let Some(indexed_roots) = self.index.read_plugin_roots(&system).await? {
                    let store = Arc::new(acp::zanzibar::store::TransactionZanzibarStore::new(
                        ctx.view.sibling(Namespace::Acpstore),
                    ));
                    let mut cache = SubjectCache::new(
                        &store,
                        #[cfg(any(test, feature = "test-fixtures"))]
                        &self.zanzibar_node_reads,
                        #[cfg(any(test, feature = "test-fixtures"))]
                        &self.zanzibar_total_reads,
                    );
                    let live_roots = self.read_active_plugin_roots(&mut cache).await?;
                    if live_roots == indexed_roots {
                        return self
                            .reconcile_affected_agents(ctx, &system, &deferred_agents)
                            .await;
                    }
                }
            }
        }
        self.update(ctx).await
    }

    async fn read_active_plugin_roots(
        &self,
        cache: &mut SubjectCache<'_>,
    ) -> Result<BTreeSet<String>> {
        let node = self.node.as_str();
        let relation = NodePermission::DocumentDelete.as_str();
        let index = super::plugin_delete_source::object(&super::plugin_delete_source::index(node));
        let roots = cache.subjects(&index, relation).await?.clone();
        let mut active_roots = BTreeSet::new();
        for subject in roots {
            let Subject::EntitySet {
                resource,
                object_id,
                relation: subject_relation,
            } = subject
            else {
                continue;
            };
            if resource != acp::NODE_RESOURCE_NAME || subject_relation != relation {
                continue;
            }
            let Some(root) = decode_source(&object_id)
                .filter(|s| s.starts_with(&super::plugin_delete_source::root_prefix(node)))
            else {
                continue;
            };
            let root_subject = Subject::entity_set(acp::NODE_RESOURCE_NAME, object_id, relation);
            if cache
                .subjects(acp::NODE_OBJECT_ID, relation)
                .await?
                .contains(&root_subject)
            {
                active_roots.insert(root);
            }
        }
        Ok(active_roots)
    }

    pub(super) async fn update(&self, ctx: &db::DocumentMutationContext<'_>) -> Result<()> {
        let view = ctx.view;
        let system = view.sibling(Namespace::Systemstore);
        let agents = documents(view, "Agent").await?;
        let contexts = documents(view, "AgentContext").await?;
        let tools = documents(view, "Tools").await?;
        let datastore_surfaces = documents(view, "DatastoreToolSurface").await?;
        let node = self.node.as_str();
        let mut surface_rows = datastore_surfaces
            .into_iter()
            .map(row)
            .collect::<Result<Vec<_>>>()?;
        // Sort by doc_id ascending so full reconciliation matches keyed
        // `BTreeSet<String>` ordering across all three dependency collections.
        surface_rows.sort_by(|(left, _), (right, _)| left.cmp(right));
        let mut surfaces_by_tenant: RapidHashMap<String, Vec<serde_json::Value>> =
            RapidHashMap::default();
        let mut indexed_surfaces = Vec::new();
        for (id, value) in surface_rows {
            if field(&value, "node_did") == Some(node) {
                if let Some(surface_id) = field(&value, "surface_id") {
                    indexed_surfaces.push((
                        id,
                        IndexedSurface {
                            surface_id: surface_id.to_owned(),
                        },
                    ));
                }
                surfaces_by_tenant
                    .entry(tenant_key(&value))
                    .or_default()
                    .push(value);
            }
        }
        let mut context_rows = contexts.into_iter().map(row).collect::<Result<Vec<_>>>()?;
        context_rows.sort_by(|(left, _), (right, _)| left.cmp(right));
        let mut context_by_id = BTreeMap::new();
        let mut indexed_contexts = Vec::new();
        for (id, value) in context_rows {
            if field(&value, "node_did") == Some(node) {
                if let Some(key) = field(&value, "context_id") {
                    indexed_contexts.push((
                        id.clone(),
                        IndexedContext {
                            context_id: key.to_owned(),
                            tools_id: self.policy.selected_tools(node, &value),
                        },
                    ));
                    context_by_id.insert((tenant_key(&value), key.to_owned()), (id, value));
                }
            }
        }
        let mut tools_rows = tools.into_iter().map(row).collect::<Result<Vec<_>>>()?;
        tools_rows.sort_by(|(left, _), (right, _)| left.cmp(right));
        let mut tools_by_id = BTreeMap::new();
        let mut indexed_tools = Vec::new();
        let mut evaluated_tools: RapidHashMap<String, Option<EvaluatedTools>> =
            RapidHashMap::default();
        for (id, value) in tools_rows {
            if field(&value, "node_did") == Some(node) {
                if let Some(key) = field(&value, "tools_id") {
                    indexed_tools.push((
                        id.clone(),
                        IndexedTools {
                            tools_id: key.to_owned(),
                            surface_ids: self.policy.selected_surfaces(node, &value),
                        },
                    ));
                    tools_by_id.insert((tenant_key(&value), key.to_owned()), (id, value));
                }
            }
        }
        let store = Arc::new(acp::zanzibar::store::TransactionZanzibarStore::new(
            view.sibling(Namespace::Acpstore),
        ));
        let actor_authority = self.projection_actor_authority(ctx, &store).await?;
        let has_prior_deferred =
            !actor_authority.can_project_nac() && self.index.has_any_deferred(&system).await?;
        let mut desired: BTreeMap<&'static str, BTreeMap<String, String>> = BTreeMap::new();
        let mut plugin_desired: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut evaluated_agents = Vec::new();
        let mut has_tenant_agent = false;
        // Agent rows are read by field: the projection serves Agents whose rows
        // omit inference_profile_id, which the typed reference owner rejects.
        for doc in agents {
            let (agent_doc, value) = row(doc)?;
            if field(&value, "node_did") != Some(node) {
                continue;
            }
            let agent_tenant = tenant_key(&value);
            let tenant_scoped = is_tenant_bounded_agent_row(&value);
            if tenant_scoped {
                has_tenant_agent = true;
            }
            if agent_projection_dispatch(tenant_scoped, actor_authority)
                == AgentProjectionDispatch::DeferToRuntimeNode
            {
                continue;
            }
            let tenant_bounded = self
                .agent_is_tenant_bounded_acp(ctx, &system, &store, &agent_doc, &value)
                .await?;
            let empty_surfaces = Vec::new();
            let resolved_ids = field(&value, "context_id")
                .and_then(|cid| context_by_id.get(&(agent_tenant.clone(), cid.to_owned())))
                .and_then(|(context_doc, context)| {
                    let tools_id = self.policy.selected_tools(node, context)?;
                    let (tools_doc, tool_value) =
                        tools_by_id.get(&(agent_tenant.clone(), tools_id))?;
                    if !evaluated_tools.contains_key(tools_doc) {
                        let tenant_surfaces = surfaces_by_tenant
                            .get(&agent_tenant)
                            .unwrap_or(&empty_surfaces);
                        let eval = self.evaluate_tools_value(tool_value, tenant_surfaces);
                        evaluated_tools.insert(tools_doc.clone(), eval);
                    }
                    Some((context_doc.as_str(), tools_doc.as_str()))
                });
            let resolved = resolved_ids.and_then(|(context_doc, tools_doc)| {
                evaluated_tools
                    .get(tools_doc)
                    .and_then(Option::as_ref)
                    .map(|eval| (context_doc, tools_doc, eval))
            });
            let Some(evaluated) =
                self.build_evaluated_agent(&agent_doc, &value, tenant_bounded, resolved)
            else {
                continue;
            };
            for (permission, source) in &evaluated.tool_sources {
                if let Some(perm) = permission_from_wire(permission) {
                    desired
                        .entry(perm.as_str())
                        .or_default()
                        .insert(source.clone(), evaluated.agent_did.clone());
                }
            }
            for (root, member) in &evaluated.plugin_members {
                plugin_desired
                    .entry(root.clone())
                    .or_default()
                    .insert(member.clone(), evaluated.agent_did.clone());
            }
            evaluated_agents.push((agent_doc, evaluated));
        }
        let defer_full =
            full_reconcile_defers(actor_authority, has_tenant_agent, has_prior_deferred);
        let mut cache = SubjectCache::new(
            &store,
            #[cfg(any(test, feature = "test-fixtures"))]
            &self.zanzibar_node_reads,
            #[cfg(any(test, feature = "test-fixtures"))]
            &self.zanzibar_total_reads,
        );
        self.reconcile_tool_sources_full(ctx, &mut cache, desired, !defer_full)
            .await?;
        let active_roots = self.update_plugins(ctx, &mut cache, plugin_desired).await?;
        if defer_full {
            self.index.mark_deferred_full(&system).await?;
        } else {
            self.rebuild_index(
                &system,
                &indexed_surfaces,
                &indexed_tools,
                &indexed_contexts,
                evaluated_agents,
                &active_roots,
            )
            .await?;
        }
        Ok(())
    }

    async fn reconcile_tool_sources_full(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        cache: &mut SubjectCache<'_>,
        mut desired: BTreeMap<&'static str, BTreeMap<String, String>>,
        sweep_unwanted: bool,
    ) -> Result<()> {
        let prefix = self.prefix();
        for permission in PERMISSIONS {
            let wanted = desired.remove(permission.as_str()).unwrap_or_default();
            let existing = cache
                .subjects(acp::NODE_OBJECT_ID, permission.as_str())
                .await?;
            let mut installed = BTreeSet::new();
            for subject in existing {
                if let Subject::EntitySet {
                    resource,
                    object_id,
                    relation,
                } = subject
                {
                    if resource == acp::NODE_RESOURCE_NAME && relation == permission.as_str() {
                        if let Some(source) =
                            decode_source(object_id).filter(|source| source.starts_with(&prefix))
                        {
                            installed.insert(source);
                        }
                    }
                }
            }
            // Native admission reads the actor's current effective permissions,
            // so every addition is staged before any removal: a re-keyed source
            // is admitted through the path it replaces (Lean
            // `Identity.GrantSets.projectBaseline` judges the pre-mutation actor).
            for (source, agent) in &wanted {
                cache
                    .apply_change(
                        ctx,
                        SourceChange {
                            permission: *permission,
                            parent: Some(source),
                            subject_kind: "actor",
                            subject: agent,
                            delete: false,
                        },
                    )
                    .await?;
                cache
                    .apply_change(
                        ctx,
                        SourceChange {
                            permission: *permission,
                            parent: None,
                            subject_kind: "source",
                            subject: source,
                            delete: false,
                        },
                    )
                    .await?;
            }
            if sweep_unwanted {
                for source in &installed {
                    if !wanted.contains_key(source) {
                        cache
                            .apply_change(
                                ctx,
                                SourceChange {
                                    permission: *permission,
                                    parent: None,
                                    subject_kind: "source",
                                    subject: source,
                                    delete: true,
                                },
                            )
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn rebuild_index(
        &self,
        system: &db::DocumentMutationView,
        surfaces: &[(String, IndexedSurface)],
        tools: &[(String, IndexedTools)],
        contexts: &[(String, IndexedContext)],
        agents: Vec<(String, EvaluatedAgent)>,
        active_roots: &RapidHashSet<String>,
    ) -> Result<()> {
        self.index.clear_all(system).await?;
        for (doc_id, entry) in surfaces {
            self.index
                .replace_surface(system, doc_id, None, Some(entry))
                .await?;
        }
        for (doc_id, entry) in tools {
            self.index
                .replace_tools(system, doc_id, None, Some(entry))
                .await?;
        }
        for (doc_id, entry) in contexts {
            self.index
                .replace_context(system, doc_id, None, Some(entry))
                .await?;
        }
        for (doc_id, evaluated) in agents {
            let entry = IndexedAgent {
                agent_did: evaluated.agent_did,
                context_id: evaluated.context_id,
                tool_sources: evaluated.tool_sources.into_iter().collect(),
                plugin_members: evaluated
                    .plugin_members
                    .into_iter()
                    .filter(|(root, _)| active_roots.contains(root))
                    .collect(),
                tenant_scoped: evaluated.tenant_scoped,
            };
            self.index
                .replace_agent(system, &doc_id, None, Some(&entry))
                .await?;
        }
        let sorted_roots: BTreeSet<String> = active_roots.iter().cloned().collect();
        self.index.write_plugin_roots(system, &sorted_roots).await?;
        self.index.mark_ready(system).await
    }

    async fn update_plugins(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        cache: &mut SubjectCache<'_>,
        mut desired: BTreeMap<String, BTreeMap<String, String>>,
    ) -> Result<RapidHashSet<String>> {
        let node = self.node.as_str();
        let permission = NodePermission::DocumentDelete;
        let relation = permission.as_str();
        let index = super::plugin_delete_source::object(&super::plugin_delete_source::index(node));
        let roots = cache.subjects(&index, relation).await?.clone();
        let mut active_roots = RapidHashSet::default();
        for subject in roots {
            let Subject::EntitySet {
                resource,
                object_id,
                relation: child_relation,
            } = subject
            else {
                continue;
            };
            if resource != acp::NODE_RESOURCE_NAME || child_relation != relation {
                continue;
            }
            let Some(root) = decode_source(&object_id)
                .filter(|s| s.starts_with(&super::plugin_delete_source::root_prefix(node)))
            else {
                continue;
            };
            let root_subject =
                Subject::entity_set(acp::NODE_RESOURCE_NAME, object_id.clone(), relation);
            let active = cache
                .subjects(acp::NODE_OBJECT_ID, relation)
                .await?
                .contains(&root_subject);
            let wanted = if active {
                active_roots.insert(root.clone());
                desired.remove(&root).unwrap_or_default()
            } else {
                BTreeMap::new()
            };
            for (member, agent) in &wanted {
                cache
                    .apply_change(
                        ctx,
                        SourceChange {
                            permission,
                            parent: Some(member),
                            subject_kind: "actor",
                            subject: agent,
                            delete: false,
                        },
                    )
                    .await?;
                cache
                    .apply_change(
                        ctx,
                        SourceChange {
                            permission,
                            parent: Some(&root),
                            subject_kind: "source",
                            subject: member,
                            delete: false,
                        },
                    )
                    .await?;
            }
            let children = cache.subjects(&object_id, relation).await?.clone();
            for child in children {
                let Subject::EntitySet {
                    resource,
                    object_id: child_object,
                    relation: child_relation,
                } = child
                else {
                    continue;
                };
                if resource != acp::NODE_RESOURCE_NAME || child_relation != relation {
                    continue;
                }
                let Some(member) = decode_source(&child_object)
                    .filter(|s| s.starts_with(&super::plugin_delete_source::member_prefix(node)))
                else {
                    continue;
                };
                if !wanted.contains_key(&member) {
                    let actors = cache.subjects(&child_object, relation).await?.clone();
                    for actor in actors {
                        if let Subject::Entity(actor) = actor {
                            cache
                                .apply_change(
                                    ctx,
                                    SourceChange {
                                        permission,
                                        parent: Some(&member),
                                        subject_kind: "actor",
                                        subject: actor.as_str(),
                                        delete: true,
                                    },
                                )
                                .await?;
                        }
                    }
                    cache
                        .apply_change(
                            ctx,
                            SourceChange {
                                permission,
                                parent: Some(&root),
                                subject_kind: "source",
                                subject: &member,
                                delete: true,
                            },
                        )
                        .await?;
                }
            }
        }
        Ok(active_roots)
    }
}

fn collect_agent_diff(
    prior: Option<&IndexedAgent>,
    next: Option<&IndexedAgent>,
    changes: &mut KeyedChanges,
) -> Result<()> {
    let mut wanted_tools = RapidHashSet::default();
    let mut wanted_plugins = RapidHashSet::default();
    if let Some(next) = next {
        for (perm_name, source) in &next.tool_sources {
            let permission = permission_from_wire(perm_name)
                .ok_or_else(|| Error::Other("unknown projected permission".into()))?;
            wanted_tools.insert((perm_name.as_str(), source.as_str()));
            changes
                .tool_adds
                .push((permission, source.clone(), next.agent_did.clone()));
        }
        for (root, member) in &next.plugin_members {
            wanted_plugins.insert((root.as_str(), member.as_str()));
            changes
                .plugin_adds
                .push((root.clone(), member.clone(), next.agent_did.clone()));
        }
    }
    if let Some(prior) = prior {
        for (perm_name, source) in &prior.tool_sources {
            if !wanted_tools.contains(&(perm_name.as_str(), source.as_str())) {
                let permission = permission_from_wire(perm_name)
                    .ok_or_else(|| Error::Other("unknown projected permission".into()))?;
                changes.tool_removes.push((permission, source.clone()));
            }
        }
        for (root, member) in &prior.plugin_members {
            if !wanted_plugins.contains(&(root.as_str(), member.as_str())) {
                changes.plugin_removes.push((
                    root.clone(),
                    member.clone(),
                    prior.agent_did.clone(),
                ));
            }
        }
    }
    Ok(())
}

async fn apply_keyed_changes(
    ctx: &db::DocumentMutationContext<'_>,
    verifier: &mut PointSubjectCache<'_>,
    changes: KeyedChanges,
) -> Result<()> {
    // Stage every addition before any removal (Lean
    // `Identity.GrantSets.projectBaseline`).
    for (permission, source, agent) in &changes.tool_adds {
        verifier
            .apply_change(
                ctx,
                SourceChange {
                    permission: *permission,
                    parent: Some(source),
                    subject_kind: "actor",
                    subject: agent,
                    delete: false,
                },
            )
            .await?;
        verifier
            .apply_change(
                ctx,
                SourceChange {
                    permission: *permission,
                    parent: None,
                    subject_kind: "source",
                    subject: source,
                    delete: false,
                },
            )
            .await?;
    }
    for (root, member, agent) in &changes.plugin_adds {
        verifier
            .apply_change(
                ctx,
                SourceChange {
                    permission: NodePermission::DocumentDelete,
                    parent: Some(member),
                    subject_kind: "actor",
                    subject: agent,
                    delete: false,
                },
            )
            .await?;
        verifier
            .apply_change(
                ctx,
                SourceChange {
                    permission: NodePermission::DocumentDelete,
                    parent: Some(root),
                    subject_kind: "source",
                    subject: member,
                    delete: false,
                },
            )
            .await?;
    }
    for (permission, source) in &changes.tool_removes {
        verifier
            .apply_change(
                ctx,
                SourceChange {
                    permission: *permission,
                    parent: None,
                    subject_kind: "source",
                    subject: source,
                    delete: true,
                },
            )
            .await?;
    }
    for (root, member, agent) in &changes.plugin_removes {
        verifier
            .apply_change(
                ctx,
                SourceChange {
                    permission: NodePermission::DocumentDelete,
                    parent: Some(member),
                    subject_kind: "actor",
                    subject: agent,
                    delete: true,
                },
            )
            .await?;
        verifier
            .apply_change(
                ctx,
                SourceChange {
                    permission: NodePermission::DocumentDelete,
                    parent: Some(root),
                    subject_kind: "source",
                    subject: member,
                    delete: true,
                },
            )
            .await?;
    }
    Ok(())
}

async fn load_document(
    view: &db::DocumentMutationView,
    system: &db::DocumentMutationView,
    name: &str,
    doc_id: &str,
) -> Result<Option<(String, serde_json::Value)>> {
    let Some(collection) =
        db::collection::loader::load_collection_from_systemstore(system, name).await?
    else {
        return Ok(None);
    };
    let id = document::DocID::from_string(doc_id)?;
    let Some(doc) = collection.get_by_doc_id(view, system, &id).await? else {
        return Ok(None);
    };
    row(doc).map(Some)
}

async fn documents(view: &db::DocumentMutationView, name: &str) -> Result<Vec<document::Document>> {
    let system = view.sibling(Namespace::Systemstore);
    let Some(collection) =
        db::collection::loader::load_collection_from_systemstore(&system, name).await?
    else {
        return Ok(Vec::new());
    };
    collection
        .get_all_with_datastore_validated(view, &system)
        .await
}

fn row(doc: document::Document) -> Result<(String, serde_json::Value)> {
    let id = doc
        .id()
        .ok_or_else(|| Error::Other("configuration document has no ID".into()))?
        .to_string();
    let mut value = serde_json::to_value(doc.to_map()?).map_err(document::Error::JsonParse)?;
    if let Some(object) = value.as_object_mut() {
        object.remove("_docID");
        object.remove("updated_at");
    }
    Ok((id, value))
}

fn is_live_agent_on_node(value: &serde_json::Value, node: &str) -> bool {
    field(value, "node_did") == Some(node)
        && value.get("enabled").and_then(serde_json::Value::as_bool) != Some(false)
}

fn field<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    value
        .get(name)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
}

fn tenant_key(value: &serde_json::Value) -> String {
    field(value, "tenant_id").unwrap_or("").to_owned()
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn decode_source_for_tests(object_id: &str) -> Option<String> {
    decode_source(object_id)
}

fn decode_source(object_id: &str) -> Option<String> {
    let hex = object_id.strip_prefix("source.")?.as_bytes();
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_chunks::<2>().0 {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        bytes.push(((high << 4) | low) as u8);
    }
    String::from_utf8(bytes).ok()
}

fn source_prefix(node: &str) -> String {
    let mut prefix = String::from("gents-tool-v1:");
    for byte in Sha256::digest(node.as_bytes()) {
        write!(&mut prefix, "{byte:02x}").expect("writing to a string cannot fail");
    }
    prefix.push(':');
    prefix
}

/// The source namespace relies on SHA-256 collision resistance to keep
/// independent Node, document, Agent, and purpose paths distinct.
pub fn tool_source(node: &str, tools: &str, context: &str, agent: &str, purpose: &str) -> String {
    let mut digest = Sha256::new();
    for part in [tools, context, agent, purpose] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    let mut source = source_prefix(node);
    for byte in digest.finalize() {
        write!(&mut source, "{byte:02x}").expect("writing to a string cannot fail");
    }
    source
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use acp::{NodePermission, Subject};
    use gents_lean_vocab::families::identity_keyed_projection_agent_projection_dispatch as dispatch_family;
    use gents_lean_vocab::families::identity_keyed_projection_full_reconcile_defers as full_defer_family;
    use gents_lean_vocab::families::identity_keyed_projection_projection_mode as keyed_family;
    use storage::namespace::Namespace;

    use super::{
        agent_projection_dispatch, full_reconcile_defers, projection_mode, AgentProjectionDispatch,
        MutationCollection, ProjectionActorAuthority, ProjectionMode, SubjectCache,
    };

    #[test]
    fn projection_mode_matches_the_lean_model() {
        keyed_family::replay::<MutationCollection, ProjectionMode>(|input| {
            projection_mode(input.collection, input.has_doc_id, input.index_ready)
        });
    }

    #[test]
    fn agent_projection_dispatch_matches_the_lean_model() {
        dispatch_family::replay::<AgentProjectionDispatch, ProjectionActorAuthority>(|input| {
            agent_projection_dispatch(input.tenant_scoped, input.actor)
        });
    }

    #[test]
    fn full_reconcile_defers_matches_the_lean_model() {
        full_defer_family::replay::<ProjectionActorAuthority>(|input| {
            full_reconcile_defers(
                input.actor,
                input.has_tenant_agent,
                input.has_prior_deferred,
            )
        });
    }

    #[nuclei::test]
    async fn subject_cache_caches_reads_and_tracks_add_then_delete() -> anyhow::Result<()> {
        let store =
            crate::test_support::TestStore::start("subject_cache_coherence", Default::default())
                .await;
        let txn = store.node.database().new_txn(false).await?;
        let zanzibar = Arc::new(acp::zanzibar::store::TransactionZanzibarStore::new(
            txn.datastore()?.sibling(Namespace::Acpstore),
        ));
        let node_reads = AtomicUsize::new(0);
        let total_reads = AtomicUsize::new(0);
        let mut cache = SubjectCache::new(&zanzibar, &node_reads, &total_reads);
        let relation = NodePermission::CollectionGet.as_str();
        let subject = Subject::entity_set(
            acp::NODE_RESOURCE_NAME,
            crate::local::plugin_delete_source::object("test-source"),
            relation,
        );

        assert!(!cache
            .subjects(acp::NODE_OBJECT_ID, relation)
            .await?
            .contains(&subject));
        assert_eq!(node_reads.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(total_reads.load(std::sync::atomic::Ordering::Relaxed), 1);

        assert!(!cache
            .subjects(acp::NODE_OBJECT_ID, relation)
            .await?
            .contains(&subject));
        assert_eq!(node_reads.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(total_reads.load(std::sync::atomic::Ordering::Relaxed), 1);

        cache.update_cached_subject(
            acp::NODE_OBJECT_ID.to_owned(),
            relation,
            subject.clone(),
            false,
        );
        assert!(cache
            .subjects(acp::NODE_OBJECT_ID, relation)
            .await?
            .contains(&subject));
        assert_eq!(node_reads.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(total_reads.load(std::sync::atomic::Ordering::Relaxed), 1);

        cache.update_cached_subject(
            acp::NODE_OBJECT_ID.to_owned(),
            relation,
            subject.clone(),
            true,
        );
        assert!(!cache
            .subjects(acp::NODE_OBJECT_ID, relation)
            .await?
            .contains(&subject));
        assert_eq!(node_reads.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(total_reads.load(std::sync::atomic::Ordering::Relaxed), 1);

        let other = crate::local::plugin_delete_source::object("other-object");
        let _ = cache
            .subjects(&other, NodePermission::DocumentDelete.as_str())
            .await?;
        assert_eq!(node_reads.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(total_reads.load(std::sync::atomic::Ordering::Relaxed), 2);

        drop(zanzibar);
        let _ = txn.discard();
        Ok(())
    }
}
