use anyhow::Result;
use gents_documents::Agent as AgentDocument;
#[cfg(any(test, feature = "test-fixtures"))]
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn upsert_agent_on(access: &ConfigAccess, document: &AgentDocument) -> Result<()> {
    let value = serde_json::to_value(document)?;
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Agent,
        add: value.clone(),
        update: value,
    }])?;
    super::apply_plan(access, "desktop.agent.save", plan).await
}

/// Saves an Agent document through the operations layer's admission
/// (`operations::agent::put_in_txn`) inside the publication transaction, so a
/// new Agent's post-commit grants are journaled by `observer`.
pub async fn upsert_agent_with_publication_on(
    access: &ConfigAccess,
    document: &AgentDocument,
    context_patch: Option<&gents_protocol::operations::agent::AgentContextPatch>,
    observer: std::sync::Arc<dyn gents_store::config_client::AgentPublicationObserver>,
    policy: &dyn gents_store::local::ToolSourcePolicy,
) -> Result<()> {
    use gents_protocol::agent_identity::AgentIdentityBinding;
    use gents_session::operations::agent::{observe, put_in_txn};
    use gents_session::surface_root::SelfConfigProcessCeiling;

    use super::principal::agent_failure;

    let ceiling = SelfConfigProcessCeiling::default();
    let binding = AgentIdentityBinding {
        creation_nonce: document.creation_nonce.clone(),
        agent_did: document.agent_did.clone(),
    };
    let owner = document.node_did.as_str();
    let admission = observe(
        access,
        owner,
        std::slice::from_ref(&document.agent_did),
        None,
    )
    .await
    .map_err(agent_failure)?;
    let result = access
        .transact_write_with_agent_publication("desktop.agent.save", observer, |txn| {
            let (admission, binding, ceiling) = (&admission, &binding, &ceiling);
            Box::pin(async move {
                put_in_txn(
                    txn,
                    owner,
                    admission,
                    document,
                    Some(binding.clone()),
                    context_patch,
                    ceiling,
                )
                .await
                .map_err(agent_failure)?;
                Ok(())
            })
        })
        .await;
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            if !super::owner_tools::projection_denied(&error) {
                return Err(error);
            }
            if let Some(candidate) = super::owner_tools::agent_save_candidate(
                access,
                owner,
                &document.agent_did,
                context_patch
                    .map(|patch| patch.context_id.as_str())
                    .or(document.context_id.as_deref()),
                context_patch.and_then(|patch| patch.changes.get("tools_id")),
            )
            .await
            {
                if let Some(refusal) = super::owner_tools::refusal_for_error(
                    access,
                    owner,
                    std::slice::from_ref(&candidate),
                    &error,
                    policy,
                )
                .await
                {
                    return Err(super::owner_tools::failure(refusal, error));
                }
            }
            Err(error)
        }
    }
}

pub async fn delete_agent_on(access: &ConfigAccess, node_did: &str, id: &str) -> Result<usize> {
    super::delete_scoped_document(
        access,
        "desktop.agent.delete",
        Collection::Agent,
        node_did,
        id,
    )
    .await
}

pub async fn delete_agent_context_on(
    access: &ConfigAccess,
    node_did: &str,
    id: &str,
) -> Result<usize> {
    super::delete_scoped_document(
        access,
        "desktop.context.delete",
        Collection::AgentContext,
        node_did,
        id,
    )
    .await
}
