use super::agent_admission::{admission_facts, AdmissionFacts, AgentCaller};
use super::agent_management::{
    agent_apply_access, agent_apply_in_txn, AgentApplyError, AgentApplyRequest, AgentApplySeams,
};
use super::agent_params::{create_params, receipt_text, recovery_for, requested_operation};
use super::*;
use agent::admit;
use gents_documents::Agent;
use gents_protocol::operations::agent::{
    AgentCreateInput, AgentCreateOperation, AgentOperationError, AgentOutcome, AgentReceipt,
};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;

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
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    admission: &ObservedAdmission,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface::SelfConfigProcessCeiling,
) -> Result<AgentReceipt<Agent>, AgentOperationError> {
    admit(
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
pub(super) async fn agent_apply(
    node: &Arc<EmbeddedNode>,
    owner: &str,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface::SelfConfigProcessCeiling,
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

/// The model's preview text: the receipt when admitted; when refused, the
/// refusal with the message and next call the commit's guidance carries.
pub(crate) async fn model_agent_outcome(
    core: &SelfConfigCore,
    args: &ConfigureAgentParams,
    experience_on_preview: bool,
) -> Result<AgentOutcome<String>, AgentApplyError> {
    let mut args = args.clone();
    if AgentCreateOperation::for_verb(requested_operation(&args)).is_some() {
        let runtime = core.runtime_identity()?;
        if runtime.did() != core.node_did() {
            return Err(anyhow!("runtime identity does not match node").into());
        }
        args.identity_binding = Some(
            gents_store::identity::provision_agent_identity(runtime)
                .map_err(anyhow::Error::from)?,
        );
    }
    let caller = AgentCaller {
        held: Some(core.held_grants()),
        node_binding: core.node_binding(),
        lockout: Some(core),
    };
    match agent_apply_access(
        &core.access()?,
        core.node_did(),
        &args,
        core.process_ceiling(),
        AgentApplySeams {
            preview: true,
            caller,
            home: core.node_home(),
            attempt: None,
        },
    )
    .await
    {
        Ok(mut receipt) => {
            if experience_on_preview {
                receipt.experience = Some(serde_json::json!("not recorded on preview"));
            }
            Ok(AgentOutcome::Admitted(receipt_text(&receipt)?))
        }
        Err(AgentApplyError::Operation(error)) => {
            let next_call = recovery_for(&args, &error);
            let rendered = command::guidance::agent_error_message(&error, &args);
            let mut outcome = error
                .preview_outcome(next_call)
                .map_err(AgentApplyError::from)?;
            if let AgentOutcome::Refused { message, .. } = &mut outcome {
                *message = rendered;
            }
            Ok(outcome)
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn model_agent_create_preview(
    core: &SelfConfigCore,
    input: &AgentCreateInput,
    experience: bool,
) -> Result<AgentOutcome<String>, AgentApplyError> {
    model_agent_outcome(core, &create_params(input, true), experience).await
}

/// The preview as text, a refusal without its rendered next call.
#[cfg(any(test, feature = "test-fixtures"))]
pub async fn model_agent_preview(
    core: &SelfConfigCore,
    args: &ConfigureAgentParams,
) -> Result<String> {
    match model_agent_outcome(core, args, false).await? {
        AgentOutcome::Admitted(text) => Ok(text),
        AgentOutcome::Refused {
            refusal, message, ..
        } => gents_session::session::output_render::ordered! {
            "admitted": false,
            "committed": false,
            "refusal": refusal.as_str(),
            "message": message,
        }
        .pretty(),
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn model_agent_mutate(
    core: &SelfConfigCore,
    identity: &dyn NodeIdentity,
    args: &ConfigureAgentParams,
) -> Result<String> {
    receipt_text(&model_agent_apply(core, identity, args.clone(), None).await?)
}

pub(crate) async fn model_agent_create(
    core: &SelfConfigCore,
    identity: &dyn NodeIdentity,
    input: &AgentCreateInput,
    attempt: Option<&crate::memory::AttemptRequest>,
) -> Result<AgentReceipt<Agent>, AgentApplyError> {
    model_agent_apply(core, identity, create_params(input, false), attempt).await
}

pub(crate) async fn model_agent_apply(
    core: &SelfConfigCore,
    identity: &dyn NodeIdentity,
    mut args: ConfigureAgentParams,
    attempt: Option<&crate::memory::AttemptRequest>,
) -> Result<AgentReceipt<Agent>, AgentApplyError> {
    let actor = core.identity()?;
    if identity.did() != actor.to_string() {
        return Err(anyhow!("agent configuration requires its selected actor signer").into());
    }
    if AgentCreateOperation::for_verb(requested_operation(&args)).is_some() {
        args.identity_binding = Some(
            gents_store::identity::provision_agent_identity_for_agent(
                &core.node_handle(),
                core.runtime_identity()?,
                identity,
                core.agent_did(),
            )
            .await
            .map_err(anyhow::Error::from)?,
        );
    }
    let receipt = agent_apply_access(
        &ConfigAccess::local_managed_agent(core.node_handle(), actor, identity)?,
        core.node_did(),
        &args,
        core.process_ceiling(),
        AgentApplySeams {
            preview: false,
            caller: AgentCaller {
                held: Some(core.held_grants()),
                node_binding: core.node_binding(),
                lockout: Some(core),
            },
            home: core.node_home(),
            attempt,
        },
    )
    .await?;
    if let Ok(runtime) = core.runtime_identity() {
        if AgentCreateOperation::for_verb(requested_operation(&args)).is_some() {
            if let Err(error) = gents_store::identity::enroll_managed_tenant_agent_member(
                &core.node_handle(),
                runtime,
                &receipt.agent.agent_did,
            )
            .await
            {
                tracing::warn!(
                    agent_did = %receipt.agent.agent_did,
                    error = %gents_protocol::error_chain::ErrorChain(&error),
                    "post-commit managed tenant specialist enrollment failed after Agent creation committed"
                );
            }
        }
        if let Err(error) = gents_store::config_client::reconcile_tool_permissions_as_node(
            &core.node_handle(),
            runtime,
        )
        .await
        {
            tracing::warn!(
                agent_did = %receipt.agent.agent_did,
                error = %gents_protocol::error_chain::ErrorChain(&error),
                "post-commit deferred tool-permission reconciliation failed; durable Systemstore marker remains pending"
            );
        }
    }
    Ok(receipt)
}
