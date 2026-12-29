use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use defra_node::Node as EmbeddedNode;
use identity::Did;
use serde_json::{json, Map, Value};

use crate::surface::SelfConfigProcessCeiling;
use gents_documents::patch::{apply_patch, ensure_admissible, FieldDelta, SelfConfigTarget};
use gents_documents::validate_desired_state_plan;
use gents_inference::operations::{OperationFailure, PlannedWrite};
use gents_protocol::operations::inference::{
    DocumentWrite, InferenceDocument, InferenceOperationError, WriteMode,
};
use gents_store::config_client::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, TransactionFailure,
};

use gents_session::agent_operations::{documents, grants, guards};
mod request;

pub use documents::{apply_tool_grant_selection, validate_tool_network_selection};
use documents::{candidate_doc, replacement_plan, shared_receipt};
pub(crate) use documents::{
    decode_merged, guard_shared_authority_in_txn, read_owned_doc, safe_diff, shared_referrers,
    shared_refusal, summarized, validate_merged_selection,
};
pub(crate) use grants::guard_reselection_keeps_grants_in_txn;
pub use grants::{guard_tools_keep_grants, reselection_keeps_grants, OperatorGrants};
pub(crate) use guards::guard_compaction_choice_in_txn;
pub use guards::profile_backend_id;
pub(crate) use guards::AgentAnchor;
pub use guards::{guard_agent_keeps_reach, guard_tools_keep_control};
pub use request::ApplyRequest;

/// A self-config write's failure: an inference operation's own refusal, with
/// the document it refused, or any other owner's failure.
#[derive(Debug, thiserror::Error)]
pub enum ApplyFailure {
    #[error("{error}")]
    Inference {
        document: InferenceDocument,
        #[source]
        error: Box<InferenceOperationError>,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

impl From<ConfigClientError> for ApplyFailure {
    fn from(error: ConfigClientError) -> Self {
        Self::Other(error.into())
    }
}

impl TransactionFailure for ApplyFailure {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Inference { .. } => None,
            Self::Other(error) => error.config_client_error(),
        }
    }
}

fn inference_failure(document: InferenceDocument) -> impl Fn(OperationFailure) -> ApplyFailure {
    move |failure| match failure {
        OperationFailure::Operation(error) => ApplyFailure::Inference {
            document,
            error: Box::new(error),
        },
        OperationFailure::Other(error) => ApplyFailure::Other(error),
    }
}

fn inference_document(target: SelfConfigTarget) -> Option<InferenceDocument> {
    match target {
        SelfConfigTarget::InferenceBackend => Some(InferenceDocument::Backend),
        SelfConfigTarget::InferenceProfile => Some(InferenceDocument::Profile),
        _ => None,
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no owned {} with ID {id:?}. This is a document ID, not an agent name. List this resource to find its exact IDs; agent get shows a role's selected Context, Tools and profile", target.collection_name())]
pub(super) struct MissingConfigDocument {
    pub target: SelfConfigTarget,
    pub id: String,
}

impl MissingConfigDocument {
    /// The missing config document an erased error carries as its root or as a context value.
    pub(super) fn in_error(error: &anyhow::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) struct MissingAgent {
    pub agent_did: String,
    pub suggestions: Vec<String>,
}

impl MissingAgent {
    /// Whether an erased error carries an unknown agent as its root or as a context value.
    pub(super) fn in_error(error: &anyhow::Error) -> bool {
        error.downcast_ref::<Self>().is_some()
    }
}

impl std::fmt::Display for MissingAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown agent_did {:?}; ", self.agent_did)?;
        match self.suggestions.as_slice() {
            [] => write!(
                f,
                "copy an exact DID from [\"agent\",\"list\"] or an agent create receipt"
            ),
            [only] => write!(f, "did you mean {only:?}?"),
            several => write!(f, "did you mean one of {several:?}?"),
        }
    }
}

pub(crate) const PREVIEW_EFFECT: &str =
    "preview: nothing was written; send the same create/update call without preview to apply";

pub const EFFECT_TIMING_NOTE: &str =
    "Own Tools change applies on your next top-level tool call (not later lines in the same script); exit the script and call it next without ending your reply. Other docs apply next request.";

fn tools_save_warnings(
    target: SelfConfigTarget,
    patch: &[(String, Option<Value>)],
    merged: &Map<String, Value>,
) -> Vec<String> {
    if target != SelfConfigTarget::Tools || !patch.iter().any(|(field, _)| field == "remote") {
        return Vec::new();
    }
    let Some(remote) = merged.get("remote").filter(|v| !v.is_null()) else {
        return Vec::new();
    };
    let Ok(remote) = serde_json::from_value::<gents_documents::RemoteTools>(remote.clone()) else {
        return Vec::new();
    };
    let empty_ids: Vec<String> = remote
        .services
        .into_iter()
        .filter(|service| service.tool_names.is_empty())
        .map(|service| service.mcp_service_id)
        .collect();
    match empty_ids.as_slice() {
        [] => Vec::new(),
        [id] => vec![format!(
            "remote.services entry {id:?} has empty tool_names (0 MCP tools exposed); add exact names (inspect with [\"mcp-service\",\"get\",{id:?}])"
        )],
        ids => {
            let preview = ids
                .iter()
                .take(2)
                .map(|id| format!("{id:?}"))
                .collect::<Vec<_>>()
                .join(", ");
            let extra = if ids.len() > 2 {
                format!(" (+{} more)", ids.len() - 2)
            } else {
                String::new()
            };
            vec![format!(
                "remote.services entries with empty tool_names (0 MCP tools exposed): {preview}{extra}; add exact names (inspect with [\"mcp-service\",\"get\",\"ID\"])"
            )]
        }
    }
}

#[derive(Clone)]
pub struct SelfConfigCore {
    node: Arc<EmbeddedNode>,
    runtime_identity: Option<Arc<dyn gents_store::identity::NodeIdentity>>,
    agent_signer: Option<gents_store::identity::ManagedAgentSigner>,
    node_did: String,
    agent_did: String,
    lockout_agent_did: String,
    no_lockout: bool,
    process_ceiling: SelfConfigProcessCeiling,
    held_grants: OperatorGrants,
    host_bash_write: bool,
    node_binding: Option<gents_documents::ConfigurationNodeBinding>,
    /// The node home this runtime runs under, so a reader-grant step names the
    /// `--home` it must run against. Several nodes run on one machine.
    node_home: Option<std::path::PathBuf>,
    registry_url: String,
}

#[derive(Debug, serde::Serialize)]
pub struct PatchOutcome {
    pub committed: bool,
    pub collection: &'static str,
    pub target_id: String,
    pub agent_did: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<Value>,
    pub created: bool,
    pub changed: Vec<FieldDelta>,
    pub effect: &'static str,
    pub doc_id: Option<String>,
    /// Present when the edited Context or Tools is shared: every agent the
    /// write reaches, and the sha256 of the document that was published.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<Value>,
    /// Present when the write changed the calling request's own Tools: what
    /// its next turn holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_turn: Option<Value>,
    /// The experience attempt this write recorded, or that a preview records
    /// nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experience: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl PatchOutcome {
    /// A shared handler's receipt as the config tool answers it.
    pub(crate) fn from_receipt(
        target: SelfConfigTarget,
        agent_did: &str,
        receipt: gents_protocol::operations::document::DocumentReceipt,
    ) -> Self {
        Self {
            committed: receipt.committed,
            collection: receipt.collection,
            target_id: receipt.id,
            agent_did: agent_did.to_owned(),
            connection: None,
            created: receipt.created,
            changed: summarized(
                target,
                receipt
                    .changed
                    .into_iter()
                    .map(|change| FieldDelta {
                        field: change.field,
                        from: change.from,
                        to: change.to,
                    })
                    .collect(),
            ),
            effect: if receipt.committed {
                EFFECT_TIMING_NOTE
            } else {
                PREVIEW_EFFECT
            },
            doc_id: receipt.doc_id,
            shared: None,
            next_turn: None,
            experience: None,
            warnings: Vec::new(),
        }
    }
}

pub fn target_destination(document: &Map<String, Value>, owner: &str) -> Value {
    json!({
        "kind": if document.get("target_node_did").and_then(Value::as_str) == Some(owner) { "local" } else { "remote" },
        "target_node_did": document.get("target_node_did"),
        "agent_did": document.get("agent_did"),
        "runtime_verified": false
    })
}

fn connection_view(
    target: SelfConfigTarget,
    anchor: &AgentAnchor,
    document: &Map<String, Value>,
    owner: &str,
) -> Option<Value> {
    match target {
        SelfConfigTarget::InferenceProfile => {
            let selected_id = anchor.ref_id("inference_profile_id");
            let profile_id = document.get("profile_id")?.as_str()?;
            let selected = selected_id.as_deref() == Some(profile_id);
            let mut view = json!({"agent_did": anchor.doc.get("agent_did"), "selected_profile_id": selected_id, "selected": selected});
            if !selected {
                view["select_with"] = json!({"argv":["agent","update"],"target_id":anchor.doc.get("agent_did"),"set":{"inference_profile_id":profile_id}});
            }
            Some(view)
        }
        SelfConfigTarget::AgentTarget => Some(target_destination(document, owner)),
        _ => None,
    }
}

#[async_trait::async_trait]
impl gents_session::agent_operations::AgentLockoutGuard for SelfConfigCore {
    async fn guard_lockout_chain_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        merged: &Map<String, Value>,
    ) -> Result<()> {
        SelfConfigCore::guard_lockout_chain_in_txn(self, txn, merged).await
    }
}

impl SelfConfigCore {
    pub fn new(node: Arc<EmbeddedNode>, node_did: String, agent_did: String) -> Result<Self> {
        if node_did.trim().is_empty() {
            bail!("self-config requires a non-empty node DID (fail closed)");
        }
        if agent_did.trim().is_empty() {
            bail!("self-config requires a non-empty agent id (fail closed)");
        }
        Ok(Self {
            node,
            runtime_identity: None,
            agent_signer: None,
            node_did,
            lockout_agent_did: agent_did.clone(),
            agent_did,
            no_lockout: false,
            process_ceiling: SelfConfigProcessCeiling::default(),
            held_grants: OperatorGrants::default(),
            host_bash_write: false,
            node_binding: None,
            node_home: None,
            registry_url: gents_pack::pack::registry::DEFAULT_REGISTRY_URL.to_owned(),
        })
    }

    pub fn inherit_invoker_capabilities(mut self, source: &Self) -> Self {
        self.agent_signer = source.agent_signer.clone();
        self.runtime_identity = source.runtime_identity.clone();
        self.host_bash_write = source.host_bash_write;
        self.node_binding = source.node_binding.clone();
        self.node_home = source.node_home.clone();
        self.registry_url = source.registry_url.clone();
        self
    }

    pub fn with_host_bash_write(mut self, enabled: bool) -> Self {
        self.host_bash_write = enabled;
        self
    }

    pub fn host_bash_write(&self) -> bool {
        self.host_bash_write
    }

    /// The registry the host serves with; `None` is the public registry.
    pub fn with_registry_url(mut self, registry_url: Option<&str>) -> Self {
        self.registry_url = gents_pack::pack::registry::resolve_registry_url(registry_url);
        self
    }

    pub fn registry_url(&self) -> &str {
        &self.registry_url
    }

    pub fn with_agent_signer(
        mut self,
        signer: Option<gents_store::identity::ManagedAgentSigner>,
    ) -> Self {
        self.agent_signer = signer;
        self
    }

    /// The only access the config tool uses (Lean
    /// `Identity.AgentBlockSigning.configToolRoute`). Every read and write acts
    /// as the invoking Agent's own managed signer: without one the command
    /// fails with `ManagedAgentSignerRequired`, and it never falls back to the
    /// Agent identity alone or to the Node.
    pub fn access(&self) -> Result<ConfigAccess> {
        let signer = self.agent_signer()?;
        let actor = self.identity()?;
        anyhow::ensure!(
            actor.as_str() != self.node_did,
            "the config tool acts as an agent; this agent's DID is the node's DID"
        );
        Ok(ConfigAccess::local_with_agent_signer(
            self.node.clone(),
            actor,
            signer,
        )?)
    }

    /// The invoking Agent's own managed signer.
    pub fn agent_signer(&self) -> Result<gents_store::identity::ManagedAgentSigner> {
        Ok(self
            .agent_signer
            .clone()
            .ok_or(gents_store::config_client::ConfigClientError::ManagedAgentSignerRequired)?)
    }

    pub fn with_runtime_identity(
        mut self,
        identity: Option<Arc<dyn gents_store::identity::NodeIdentity>>,
    ) -> Self {
        self.runtime_identity = identity;
        self
    }

    pub fn runtime_identity(&self) -> Result<&dyn gents_store::identity::NodeIdentity> {
        self.runtime_identity
            .as_deref()
            .context("agent creation requires the local runtime identity")
    }

    pub fn with_no_lockout(mut self, no_lockout: bool) -> Self {
        self.no_lockout = no_lockout;
        self
    }

    pub fn with_node_binding(
        mut self,
        binding: Option<gents_documents::ConfigurationNodeBinding>,
    ) -> Self {
        self.node_binding = binding;
        self
    }

    pub async fn refresh_node_binding(
        &self,
    ) -> Result<Option<gents_documents::ConfigurationNodeBinding>> {
        let Some(binding) = self.node_binding.as_ref() else {
            return Ok(None);
        };
        let runtime = self.runtime_identity()?;
        anyhow::ensure!(
            runtime.did() == self.node_did && self.node.node_identity_did() == Some(runtime.did()),
            "runtime identity does not match the Node binding"
        );
        let actor = identity::Did::new(runtime.did())?;
        let access = ConfigAccess::local_as(self.node.clone(), actor);
        let node_did = self.node_did.as_str();
        let (observed, default_agent_did) = access
            .transact_readonly("self_config.pack_node_binding", |txn| {
                Box::pin(async move {
                    let observed = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Node,
                        node_did,
                        node_did,
                    )
                    .await?;
                    let default_agent_did =
                        gents_documents::load_default_agent_did_in_txn(txn, node_did).await?;
                    Ok::<_, anyhow::Error>((observed, default_agent_did))
                })
            })
            .await?;
        let observed = observed.context("runtime cannot observe its Node for pack preparation")?;
        anyhow::ensure!(
            observed.0 == binding.doc_id,
            "Node binding changed before pack preparation"
        );
        let mut refreshed = binding.clone();
        refreshed.enabled = observed
            .1
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        refreshed.default_agent_did = default_agent_did;
        Ok(Some(refreshed))
    }

    pub fn node_binding(&self) -> Option<&gents_documents::ConfigurationNodeBinding> {
        self.node_binding.as_ref()
    }

    /// The operator grants the invoking agent holds. Sibling cores built for
    /// a catalog-authorized target carry the invoker's grants, never the
    /// target's.
    pub fn with_held_grants(mut self, held: OperatorGrants) -> Self {
        self.held_grants = held;
        self
    }

    pub fn held_grants(&self) -> &OperatorGrants {
        &self.held_grants
    }

    /// Preserve the invoking agent as the recoverability anchor while a
    /// catalog-authorized command targets a sibling agent.
    pub fn with_lockout_agent_did(mut self, agent_did: String) -> Self {
        self.lockout_agent_did = agent_did;
        self
    }

    pub fn with_process_ceiling(mut self, process_ceiling: SelfConfigProcessCeiling) -> Self {
        self.process_ceiling = process_ceiling;
        self
    }

    pub fn process_ceiling(&self) -> &SelfConfigProcessCeiling {
        &self.process_ceiling
    }

    pub fn node_did(&self) -> &str {
        &self.node_did
    }

    /// The node home this runtime runs under, when it knows one.
    pub fn node_home(&self) -> Option<&std::path::Path> {
        self.node_home.as_deref()
    }

    pub fn with_node_home(mut self, home: Option<std::path::PathBuf>) -> Self {
        self.node_home = home;
        self
    }

    pub fn agent_did(&self) -> &str {
        &self.agent_did
    }

    pub fn is_foreign_target(&self) -> bool {
        self.lockout_agent_did != self.agent_did
    }

    pub fn node_handle(&self) -> Arc<EmbeddedNode> {
        self.node.clone()
    }

    pub fn identity(&self) -> Result<Did> {
        Did::new(self.lockout_agent_did.clone())
            .map_err(|error| anyhow!("selected agent DID is not ACP-addressable: {error}"))
    }

    pub(crate) async fn load_agent_anchor(&self, txn: &ConfigApplyTxn<'_>) -> Result<AgentAnchor> {
        load_agent_anchor_for(txn, &self.node_did, &self.agent_did).await
    }

    pub async fn apply(&self, request: ApplyRequest<'_>) -> Result<PatchOutcome, ApplyFailure> {
        self.apply_with_experience(request, None).await
    }

    /// A commit that also stages the experience attempt it carries in the
    /// same transaction, after the configuration write succeeds.
    pub async fn apply_with_experience(
        &self,
        request: ApplyRequest<'_>,
        attempt: Option<crate::memory::AttemptRequest>,
    ) -> Result<PatchOutcome, ApplyFailure> {
        ensure_admissible(request.target, &request.patch).map_err(anyhow::Error::from)?;

        let this = self;
        let request = &request;
        let outcome = self
            .access()?
            .transact_write("self_config.apply", move |txn| {
                let attempt = attempt.clone();
                Box::pin(async move {
                    let mut outcome = this.apply_in_txn(txn, request).await?;
                    if let Some(attempt) = attempt {
                        let targets = [crate::memory::ExperienceTarget::from_changes(
                            outcome.collection,
                            &outcome.target_id,
                            outcome.doc_id.clone(),
                            &outcome.changed,
                        )];
                        let summary = crate::memory::change_summary(
                            outcome.collection,
                            &outcome.target_id,
                            &outcome.changed,
                        );
                        let staged = attempt
                            .stage_in_txn(txn, this.node_did(), &targets, &summary)
                            .await
                            .map_err(ApplyFailure::Other)?;
                        outcome.experience = Some(json!({
                            "attempt_key": staged.attempt_key,
                            "problem_key": staged.problem_key,
                        }));
                    }
                    Ok(outcome)
                })
            })
            .await
            .map_err(|failure| match failure {
                ApplyFailure::Other(error) => {
                    let msg = format!("{error:#}");
                    let context = if request.target == SelfConfigTarget::Trigger
                        && msg.contains("not document owner")
                        && msg.contains("cannot create actor relationship")
                    {
                        "committing Trigger self-config patch (this Trigger references an EventSource or Task owned by another actor whose reader relationship this agent cannot grant; ask its owner to grant reader access, or create an EventSource you own with the same source_collection/filter and reference it instead)".to_owned()
                    } else {
                        format!(
                            "committing {} self-config patch",
                            request.target.collection_name()
                        )
                    };
                    ApplyFailure::Other(error.context(context))
                }
                refused => refused,
            })?;
        if matches!(
            request.target,
            SelfConfigTarget::Agent
                | SelfConfigTarget::AgentContext
                | SelfConfigTarget::Tools
                | SelfConfigTarget::DatastoreToolSurface
        ) {
            if let Ok(runtime) = self.runtime_identity() {
                if let Err(error) = gents_store::config_client::reconcile_tool_permissions_as_node(
                    &self.node_handle(),
                    runtime,
                )
                .await
                {
                    tracing::warn!(
                        target = request.target.collection_name(),
                        error = %gents_protocol::error_chain::ErrorChain(&error),
                        "post-commit deferred tool-permission reconciliation failed; durable Systemstore marker remains pending"
                    );
                }
            }
        }
        Ok(PatchOutcome {
            committed: true,
            ..outcome
        })
    }

    /// The stored document, the candidate the patch produces and whether it
    /// is new. A backend or profile is merged and admitted by the inference
    /// operations' handler, which every client shares; its plan is returned
    /// for the commit.
    async fn candidate_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        request: &ApplyRequest<'_>,
        unique_value: &str,
    ) -> Result<
        (
            Map<String, Value>,
            Map<String, Value>,
            bool,
            Option<PlannedWrite>,
        ),
        ApplyFailure,
    > {
        if let Some(document) = inference_document(request.target) {
            let write = DocumentWrite {
                document,
                id: unique_value.to_owned(),
                mode: if request.require_create {
                    WriteMode::Create
                } else if request.allow_create {
                    WriteMode::Put
                } else {
                    WriteMode::Update
                },
                patch: request.patch.clone(),
            };
            let merged = gents_inference::operations::merge_in_txn(txn, &self.node_did, &write)
                .await
                .map_err(inference_failure(document))?;
            match document {
                InferenceDocument::Backend => {
                    decode_merged::<gents_documents::InferenceBackend>(
                        document.collection_name(),
                        merged.candidate(),
                    )?;
                }
                InferenceDocument::Profile => {
                    decode_merged::<gents_documents::InferenceProfile>(
                        document.collection_name(),
                        merged.candidate(),
                    )?;
                }
            }
            let planned = merged
                .admit_in_txn(txn)
                .await
                .map_err(inference_failure(document))?;
            return Ok((
                planned.stored().cloned().unwrap_or_default(),
                planned.candidate().clone(),
                planned.created(),
                Some(planned),
            ));
        }
        let stored = read_owned_doc(txn, request.target, &self.node_did, unique_value).await?;
        let (stored_doc, creating) = match stored {
            Some(_) if request.require_create => {
                return Err(anyhow!(
                    "{} {unique_value:?} already exists; use update with its exact ID",
                    request.target.collection_name()
                )
                .into())
            }
            Some((_, doc)) => (doc, false),
            None if request.allow_create => (Map::new(), true),
            None => {
                return Err(anyhow::Error::from(MissingConfigDocument {
                    target: request.target,
                    id: unique_value.to_owned(),
                })
                .into())
            }
        };
        let mut merged = apply_patch(request.target, &stored_doc, &request.patch);
        if creating {
            (request.on_create)(unique_value, &mut merged)?;
        }
        Ok((stored_doc, merged, creating, None))
    }

    async fn apply_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        request: &ApplyRequest<'_>,
    ) -> Result<PatchOutcome, ApplyFailure> {
        let anchor = self.load_agent_anchor(txn).await?;
        let unique_value = (request.resolve_unique)(&anchor)?;
        let (stored_doc, mut merged, creating, planned) =
            self.candidate_in_txn(txn, request, &unique_value).await?;

        (request.normalize)(txn, &anchor, &stored_doc, &mut merged).await?;
        (request.validate)(txn, &anchor, &stored_doc, &merged).await?;
        guard_reselection_keeps_grants_in_txn(
            txn,
            self.node_did(),
            self.held_grants(),
            request.target,
            (!creating).then_some(&stored_doc),
            &merged,
        )
        .await?;

        if self.no_lockout && request.guard_selected_chain {
            if self.lockout_agent_did == self.agent_did {
                (request.guard)(&anchor, &stored_doc, &merged)?;
            }
            self.guard_candidate_chain(txn, request.target, &merged)
                .await?;
        }
        (request.admit)(&stored_doc, &merged)?;

        let changed = safe_diff(request.target, &stored_doc, &merged);
        let shared =
            shared_receipt(txn, request.target, &self.node_did, &unique_value, &merged).await?;
        let doc_id = match (&planned, inference_document(request.target)) {
            (Some(planned), Some(document)) => planned
                .commit_in_txn(txn, self.node_binding())
                .await
                .map_err(inference_failure(document))?
                .doc_id
                .context("published config is missing")?,
            _ => {
                let caller_tenant = txn.caller_agent_tenant_id(&self.node_did).await?;
                let plan = replacement_plan(request.target, &merged, caller_tenant.as_deref())?;
                gents_documents::apply_desired_state_plan_with_node_binding(
                    txn,
                    &plan,
                    self.node_binding(),
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await?;
                read_owned_doc(txn, request.target, &self.node_did, &unique_value)
                    .await?
                    .context("published config is missing")?
                    .0
            }
        };

        let warnings = tools_save_warnings(request.target, &request.patch, &merged);
        Ok(PatchOutcome {
            collection: request.target.collection_name(),
            agent_did: self.agent_did.clone(),
            connection: connection_view(request.target, &anchor, &merged, &self.node_did),
            target_id: unique_value,
            doc_id: Some(doc_id),
            created: creating,
            committed: false,
            changed,
            shared,
            next_turn: None,
            experience: None,
            warnings,
            effect: if request.target == SelfConfigTarget::DatastoreToolSurface {
                "Install schemas first. Read tools get, add ID to set.datastore.datastore_tool_surface_ids (keep existing). Own Tools apply on your next top-level tool call (exit script, without ending your reply)."
            } else if creating && request.target == SelfConfigTarget::InferenceProfile {
                "Creating a profile does not select it for an agent. To use it, call agent update with set.inference_profile_id equal to this target_id. Selecting it preserves the previous profile and its settings. The selection applies to later requests after reconciliation."
            } else if request.target == SelfConfigTarget::Tools
                && request.patch.iter().any(|(field, _)| field == "agents")
                && merged.get("agents").is_some_and(|group| {
                    group.get("enabled").and_then(Value::as_bool) != Some(true)
                        && group
                            .get("target_ids")
                            .and_then(Value::as_array)
                            .is_some_and(|ids| !ids.is_empty())
                })
            {
                "Selected targets are inactive: agents.enabled is not true. Read tools get, set set.agents {enabled:true, target_ids:[...]}. Own Tools apply on your next top-level tool call (exit script, without ending your reply)."
            } else {
                EFFECT_TIMING_NOTE
            },
        })
    }

    /// The Tools `self_config_no_lockout` reach of the invoking Agent, checked
    /// against a candidate Agent document an agent edit would publish.
    pub(super) async fn guard_lockout_chain_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        candidate_agent: &Map<String, Value>,
    ) -> Result<()> {
        if !self.no_lockout {
            return Ok(());
        }
        self.guard_candidate_chain(txn, SelfConfigTarget::Agent, candidate_agent)
            .await
    }

    async fn guard_candidate_chain(
        &self,
        txn: &ConfigApplyTxn<'_>,
        target: SelfConfigTarget,
        merged: &Map<String, Value>,
    ) -> Result<()> {
        let agent = candidate_doc(
            txn,
            self.node_did(),
            SelfConfigTarget::Agent,
            &self.lockout_agent_did,
            target,
            merged,
        )
        .await?;
        anyhow::ensure!(
            agent.get("enabled").and_then(Value::as_bool) != Some(false),
            "no-lockout: agent disabled"
        );
        let context_id = agent
            .get("context_id")
            .and_then(Value::as_str)
            .context("no-lockout: Agent.context_id is missing; preserve the current Context selection or select an existing Context")?;
        let context = candidate_doc(
            txn,
            self.node_did(),
            SelfConfigTarget::AgentContext,
            context_id,
            target,
            merged,
        )
        .await?;
        let tools_id = context
            .get("tools_id")
            .and_then(Value::as_str)
            .with_context(|| format!("no-lockout: Context {context_id:?} has no tools_id; select existing Tools that preserve your config access"))?;
        let tools = candidate_doc(
            txn,
            self.node_did(),
            SelfConfigTarget::Tools,
            tools_id,
            target,
            merged,
        )
        .await?;
        guard_tools_keep_control(&self.stored_lockout_tools(txn).await?, &tools)?;
        let profile_id = agent
            .get("inference_profile_id")
            .and_then(Value::as_str)
            .context(
                "no-lockout: Agent.inference_profile_id is missing; select an existing profile",
            )?;
        let profile = candidate_doc(
            txn,
            self.node_did(),
            SelfConfigTarget::InferenceProfile,
            profile_id,
            target,
            merged,
        )
        .await?;
        let backend_id = profile
            .get("backend_id")
            .and_then(Value::as_str)
            .context("no-lockout: backend missing")?;
        let backend = candidate_doc(
            txn,
            self.node_did(),
            SelfConfigTarget::InferenceBackend,
            backend_id,
            target,
            merged,
        )
        .await?;
        anyhow::ensure!(
            backend.get("enabled").and_then(Value::as_bool) != Some(false),
            "no-lockout: backend disabled"
        );
        Ok(())
    }

    async fn stored_lockout_tools(&self, txn: &ConfigApplyTxn<'_>) -> Result<Map<String, Value>> {
        let owner = self.node_did();
        let read = |target, id: String| async move {
            read_owned_doc(txn, target, owner, &id)
                .await?
                .map(|(_, doc)| doc)
                .context("no-lockout: stored reference chain is incomplete")
        };
        let agent = read(SelfConfigTarget::Agent, self.lockout_agent_did.clone()).await?;
        let field = |doc: &Map<String, Value>, name: &str| {
            doc.get(name)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .with_context(|| format!("no-lockout: stored {name} missing"))
        };
        let context = read(SelfConfigTarget::AgentContext, field(&agent, "context_id")?).await?;
        read(SelfConfigTarget::Tools, field(&context, "tools_id")?).await
    }

    pub async fn preview(&self, request: ApplyRequest<'_>) -> Result<PatchOutcome, ApplyFailure> {
        ensure_admissible(request.target, &request.patch).map_err(anyhow::Error::from)?;
        let identity = self.identity()?;
        let this = self;
        let request = &request;
        ConfigAccess::transact_local_readonly(
            &self.node,
            Some(identity),
            "self_config.preview",
            move |txn| Box::pin(async move { this.preview_in_txn(txn, request).await }),
        )
        .await
    }

    async fn preview_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        request: &ApplyRequest<'_>,
    ) -> Result<PatchOutcome, ApplyFailure> {
        let anchor = self.load_agent_anchor(txn).await?;
        let unique_value = (request.resolve_unique)(&anchor)?;
        let (stored_doc, mut merged, creating, _) =
            self.candidate_in_txn(txn, request, &unique_value).await?;
        (request.normalize)(txn, &anchor, &stored_doc, &mut merged).await?;
        (request.validate)(txn, &anchor, &stored_doc, &merged).await?;
        guard_reselection_keeps_grants_in_txn(
            txn,
            self.node_did(),
            self.held_grants(),
            request.target,
            (!creating).then_some(&stored_doc),
            &merged,
        )
        .await?;
        if self.no_lockout && request.guard_selected_chain {
            if self.lockout_agent_did == self.agent_did {
                (request.guard)(&anchor, &stored_doc, &merged)?;
            }
            self.guard_candidate_chain(txn, request.target, &merged)
                .await?;
        }
        (request.admit)(&stored_doc, &merged)?;
        let caller_tenant = txn.caller_agent_tenant_id(&self.node_did).await?;
        validate_desired_state_plan(
            txn,
            &replacement_plan(request.target, &merged, caller_tenant.as_deref())?,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await?;
        let shared =
            shared_receipt(txn, request.target, &self.node_did, &unique_value, &merged).await?;
        let warnings = tools_save_warnings(request.target, &request.patch, &merged);
        Ok(PatchOutcome {
            collection: request.target.collection_name(),
            agent_did: self.agent_did.clone(),
            changed: safe_diff(request.target, &stored_doc, &merged),
            connection: connection_view(request.target, &anchor, &merged, &self.node_did),
            target_id: unique_value,
            doc_id: None,
            created: creating,
            committed: false,
            shared,
            next_turn: None,
            experience: None,
            warnings,
            effect: PREVIEW_EFFECT,
        })
    }
}

/// Load one agent's anchor by exact `agent_did`, for the invoking agent or for
/// a sibling the write reaches. Fails closed when the row is owned elsewhere.
pub(crate) async fn load_agent_anchor_for(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> Result<AgentAnchor> {
    let Some((_doc_id, doc)) =
        read_owned_doc(txn, SelfConfigTarget::Agent, node_did, agent_did).await?
    else {
        return Err(MissingAgent {
            agent_did: agent_did.to_owned(),
            suggestions: Vec::new(),
        }
        .into());
    };
    let owner = doc.get("node_did").and_then(Value::as_str).unwrap_or("");
    if owner != node_did {
        bail!("agent {agent_did} is owned by {owner:?}, not this node — self-config is self only");
    }
    let context = match doc.get("context_id").and_then(Value::as_str) {
        Some(context_id) => {
            read_owned_doc(txn, SelfConfigTarget::AgentContext, node_did, context_id)
                .await?
                .context("context not found")?
                .1
        }
        None => Map::new(),
    };
    let profile_id = doc
        .get("inference_profile_id")
        .and_then(Value::as_str)
        .context("agent inference profile is missing")?;
    let profile = read_owned_doc(
        txn,
        SelfConfigTarget::InferenceProfile,
        node_did,
        profile_id,
    )
    .await?
    .context("profile not found")?
    .1;
    let execution = match profile.get("execution_id").and_then(Value::as_str) {
        Some(id) => {
            read_owned_doc(txn, SelfConfigTarget::InferenceExecution, node_did, id)
                .await?
                .context("execution not found")?
                .1
        }
        None => Map::new(),
    };
    Ok(AgentAnchor {
        doc,
        context,
        profile,
        execution,
    })
}
