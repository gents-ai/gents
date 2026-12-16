use anyhow::Result;
use gents_documents::apply_desired_state_plan;
use gents_documents::{
    read_desired_state_record_in_txn, DesiredStateApplyDocument, DesiredStateApplyPlan,
};
use gents_store::collection::Collection;
use serde_json::Value;

use crate::config_bundle::select_apply_collection_docs;
#[cfg(test)]
use crate::config_writes::ConfigAccess;
use crate::config_writes::ConfigApplyTxn;
use crate::desired_state::{self, DesiredApplyBundle};
use crate::shared::{ConfigApplyCounts, ConfigExportBundle};

pub(crate) fn diff_has_pending_apply(
    counts: &desired_state::DesiredStateDiffCollectionsCounts,
) -> bool {
    counts.has_pending_apply()
}

pub(crate) fn config_apply_counts_changed(counts: &ConfigApplyCounts) -> bool {
    counts.changed()
}

pub(crate) async fn apply_desired_state_changes(
    txn: &ConfigApplyTxn<'_>,
    desired_bundle: &DesiredApplyBundle,
    planned: &desired_state::DesiredStateDiffReport,
) -> Result<ConfigApplyCounts> {
    let bundle = desired_bundle.as_bundle();
    // Validate the complete input's owner, including unselected authoring roots.
    desired_state::manifest_from_export_bundle(bundle)?;
    anyhow::ensure!(
        planned.node_did == bundle.node_did,
        "apply plan owner differs from desired configuration"
    );
    anyhow::ensure!(
        planned.live_validation_errors.is_empty(),
        "cannot apply invalid configuration diff: {:?}",
        planned.live_validation_errors
    );
    let mut documents = Vec::new();
    let mut removals = Vec::new();
    for collection in Collection::ALL {
        for document in select_apply_docs_for_collection(bundle, planned, collection)? {
            documents.push(DesiredStateApplyDocument {
                collection,
                add: document.clone(),
                update: document,
            });
        }
        removals.extend(
            planned
                .collections
                .get(collection)
                .delete
                .iter()
                .map(|id| (collection, bundle.node_did.clone(), id.clone())),
        );
    }
    let mut plan = DesiredStateApplyPlan::new(documents)?.with_removals(removals)?;
    gents_inference::operations::admit_plan_in_txn(txn, &mut plan).await?;
    let counts = apply_selected_plan(txn, &plan).await?;
    if txn.actor_did().is_some() {
        if let Some(engineer_did) = applied_engineer_agent_did(&bundle.config) {
            gents_documents::provision_admin_engineer(txn, &bundle.node_did, engineer_did).await?;
        }
    }
    Ok(counts)
}

pub(crate) fn applied_engineer_agent_did(
    config: &gents_documents::NodeExportConfig,
) -> Option<&str> {
    let default_did = config
        .default_agent_selection
        .as_ref()
        .and_then(|selection| selection.default_agent_did.as_deref())?;
    let agent = config
        .agents
        .iter()
        .find(|agent| agent.agent_did == default_did && agent.enabled)?;
    let is_engineer = agent
        .tags
        .iter()
        .any(|tag| tag == gents_tools::builtin::self_config::ENGINEER_AGENT_TAG);
    if !is_engineer {
        return None;
    }
    let context_id = agent.context_id.as_deref()?;
    let tools_id = config
        .contexts
        .iter()
        .find(|ctx| ctx.context_id == context_id)?
        .tools_id
        .as_deref()?;
    let tools = config
        .tools
        .iter()
        .find(|tools| tools.tools_id == tools_id)?;
    let has_self_config = tools
        .self_config
        .as_ref()
        .and_then(|cfg| cfg.enable_self_config)
        .unwrap_or(false);
    has_self_config.then_some(default_did)
}

async fn apply_selected_plan(
    txn: &ConfigApplyTxn<'_>,
    plan: &DesiredStateApplyPlan,
) -> Result<ConfigApplyCounts> {
    let mut counts = ConfigApplyCounts::default();
    for (collection, owner, id) in plan.removals() {
        if read_desired_state_record_in_txn(txn, *collection, owner, id)
            .await?
            .is_some()
        {
            counts.add(*collection, 1);
        }
    }
    // Enumeration order is deterministic; it does not establish reference safety.
    let applied =
        apply_desired_state_plan(txn, plan, &gents_inference::resolved::ProviderProfilePolicy)
            .await?;
    for collection in Collection::ALL {
        counts.add(collection, applied.get(collection));
    }
    Ok(counts)
}

fn select_apply_docs_for_collection(
    desired_bundle: &ConfigExportBundle,
    planned: &desired_state::DesiredStateDiffReport,
    collection: Collection,
) -> Result<Vec<Value>> {
    let diff = planned.collections.get(collection);
    let docs = desired_bundle.docs_for_collection(collection)?;

    select_apply_collection_docs(
        &docs,
        collection.unique_field(),
        collection.graphql_type(),
        diff,
    )
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod transaction_tests;
