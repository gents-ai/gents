#[cfg(any(test, feature = "test-fixtures"))]
use std::sync::Arc;

use anyhow::Result;
use gents_documents::patch::FieldDelta;
use gents_documents::Agent;
use gents_protocol::operations::agent::{AgentOperationError, AgentReceipt};
use gents_protocol::operations::StringUpdate;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};

pub mod agent;
pub mod agent_admission;
pub mod agent_clone;
pub mod agent_management;
pub mod agent_params;
pub mod contracts;
pub mod documents;
pub mod grants;
pub mod guards;
pub mod tools_operation;

pub use agent_admission::{
    admission_facts, catalog_from_documents, holds_agent_catalog, AdmissionFacts, AgentCaller,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use agent_management::agent_mutate;
pub use agent_management::{
    agent_apply_access, agent_apply_in_txn, apply_agent, configure_agent, create_agent,
    preview_agent, AgentApplyError, AgentApplyRequest, AgentApplySeams,
};
pub use agent_params::{create_params, receipt_text, recovery_for, requested_operation};
pub use documents::{
    apply_tool_grant_selection, candidate_doc, decode_merged, guard_shared_authority_in_txn,
    read_owned_doc, replacement_plan, safe_diff, shared_receipt, shared_referrers, shared_refusal,
    summarized, validate_merged_selection, validate_tool_network_selection,
};
pub use grants::{
    guard_reselection_keeps_grants_in_txn, guard_tools_keep_grants, reselection_keeps_grants,
    OperatorGrants,
};
pub use guards::{
    guard_agent_keeps_reach, guard_compaction_choice_in_txn, guard_tools_keep_control,
    profile_backend_id, AgentAnchor,
};

#[async_trait::async_trait]
pub trait AgentLockoutGuard: Send + Sync {
    async fn guard_lockout_chain_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        merged: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()>;
}

/// Lean `SelfConfig.StructuredConfig.experienceStaged`: a write stages its
/// attempt exactly when it commits outside a preview; the transaction is the
/// guarantee.
#[derive(Debug)]
pub struct StagedAttempt {
    pub attempt_key: String,
    pub problem_key: String,
}

#[async_trait::async_trait]
pub trait AttemptStager: Send + Sync {
    async fn stage_changes_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        owner: &str,
        collection: &str,
        target_id: &str,
        doc_id: Option<String>,
        changes: &[FieldDelta],
    ) -> Result<StagedAttempt>;
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigureAgentParams {
    pub action: String,
    #[serde(default)]
    pub identity_binding: Option<gents_protocol::agent_identity::AgentIdentityBinding>,
    #[serde(default)]
    pub operation: Option<String>,
    #[serde(default)]
    pub display_name: StringUpdate,
    #[serde(default)]
    pub description: StringUpdate,
    #[serde(default)]
    pub system_prompt: StringUpdate,
    #[serde(default)]
    pub agent_did: Option<String>,
    #[serde(default)]
    pub clone_from: Option<String>,
    #[serde(default)]
    pub root: StringUpdate,
    #[serde(default)]
    pub preset: StringUpdate,
    #[serde(default)]
    pub profile_id: StringUpdate,
    /// `Clear` selects no Context. On create it selects an existing Context
    /// instead of generating one.
    #[serde(default)]
    pub context_id: StringUpdate,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Replaces the whole list; an empty list clears it.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub make_default: bool,
    #[serde(default)]
    pub enable_lsp: Option<bool>,
    #[serde(default)]
    pub network_mode: Option<gents_loop::tool_policy::CommandNetworkMode>,
    /// A whole Agent document to write (`operations::agent::put`): the edit
    /// of its changed writable fields when it exists, else a create.
    #[serde(skip)]
    pub put: Option<Box<Agent>>,
    /// Set only by an operator write; an Agent's own tool input cannot carry
    /// it, so an Agent never changes its own worker count. `Some(None)` clears.
    #[serde(skip)]
    pub request_workers: Option<Option<i64>>,
    /// Operator only, like `request_workers`: the Agent cannot set its own cap
    /// on workerless waits. `Some(None)` clears.
    #[serde(skip)]
    pub wait_cap: Option<Option<i64>>,
}

/// The grants and default observed for one access, for a caller that
/// admits agent writes inside a transaction it already holds on that access.
pub struct ObservedAdmission {
    facts: AdmissionFacts,
    actor_did: String,
    /// The node home the runtime runs under, when its caller knows one.
    node_home: Option<std::path::PathBuf>,
}

/// Observes what `access` holds over `targets` before its transaction opens:
/// a transaction reads only as its own actor, and the default must be read
/// authoritatively.
pub async fn observe_admission(
    access: &ConfigAccess,
    owner: &str,
    targets: &[String],
) -> Result<ObservedAdmission, AgentOperationError> {
    Ok(ObservedAdmission {
        facts: admission_facts(access, owner, targets).await?,
        actor_did: access.actor_did().unwrap_or_default(),
        node_home: None,
    })
}

impl ObservedAdmission {
    /// Attach the node home the runtime runs under, so a reader-grant step
    /// names the `--home` the grant must run against.
    pub fn with_node_home(mut self, home: Option<std::path::PathBuf>) -> Self {
        self.node_home = home;
        self
    }
}

/// The operations layer's commit inside the caller's transaction, for a
/// front end whose agent write is one part of a larger atomic save. The
/// transaction must be on the access `admission` was observed for.
pub async fn apply_agent_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    admission: &ObservedAdmission,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
) -> Result<AgentReceipt<Agent>, AgentOperationError> {
    agent::admit(
        txn.actor_did().unwrap_or_default() == admission.actor_did,
        AgentOperationError::AdmissionActorMismatch,
    )?;
    Ok(agent_apply_in_txn(
        txn,
        &AgentApplyRequest {
            owner,
            args,
            ceiling,
            preview: false,
            facts: &admission.facts,
            actor_did: &admission.actor_did,
            caller: AgentCaller::default(),
            home: admission.node_home.as_deref(),
            attempt: None,
        },
    )
    .await?)
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn agent_apply(
    node: &Arc<defra_node::Node>,
    owner: &str,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
    preview: bool,
) -> Result<String> {
    let receipt = agent_apply_access(
        &ConfigAccess::local(node.clone()),
        owner,
        args,
        ceiling,
        AgentApplySeams {
            preview,
            caller: AgentCaller::default(),
            home: None,
            attempt: None,
        },
    )
    .await?;
    receipt_text(&receipt)
}
