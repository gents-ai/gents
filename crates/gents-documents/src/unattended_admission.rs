#[derive(Debug, thiserror::Error)]
pub enum UnattendedAgentAdmissionError {
    #[error("unattended admission actor does not match the selected Agent")]
    ActorMismatch,
    #[error("selected Agent configuration is unavailable")]
    AgentUnavailable,
    #[error("selected Agent is disabled")]
    AgentDisabled,
    #[error("selected Agent cannot invoke this Agent")]
    InvokeDenied,
    #[error("selected Agent observation failed: {0}")]
    Observation(#[source] anyhow::Error),
}

/// Observe the selected Agent's current native invoke authority in the fresh
/// admission transaction. The caller authenticates the transaction actor;
/// already admitted work continues under its own native effect checks.
pub async fn observe_unattended_agent_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    selected: &str,
) -> std::result::Result<(), UnattendedAgentAdmissionError> {
    use UnattendedAgentAdmissionError as Error;
    if txn.actor_did() != Some(selected) {
        return Err(Error::ActorMismatch);
    }
    let (doc, value) = crate::read_desired_state_record_in_txn(
        txn,
        gents_store::collection::Collection::Agent,
        owner,
        selected,
    )
    .await
    .map_err(Error::Observation)?
    .ok_or(Error::AgentUnavailable)?;
    let agent: super::Agent = serde_json::from_value(crate::strip_tenant_metadata(&value))
        .map_err(|error| Error::Observation(error.into()))?;
    if !agent.enabled {
        return Err(Error::AgentDisabled);
    }
    let actor = identity::Did::new(selected).map_err(|error| Error::Observation(error.into()))?;
    let allowed = txn
        .actor_holds_document_permission(
            &actor,
            "Agent",
            &[doc],
            defra_node::DocumentAccessMode::Named {
                permission: "invoke".into(),
                node_permission: acp::nac::NodePermission::DocumentUpdate,
            },
        )
        .await
        .map_err(|error| Error::Observation(error.into()))?;
    if allowed {
        Ok(())
    } else {
        Err(Error::InvokeDenied)
    }
}

#[cfg(test)]
mod tests;
