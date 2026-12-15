use anyhow::Result;
use gents_documents::apply_desired_state_plan;
use gents_documents::patch::SelfConfigTarget;
use gents_documents::{read_desired_state_record_in_txn, read_desired_state_typed_in_txn};
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_documents::{EventSource, Schedule, Task, Trigger};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

pub async fn upsert_task_on(access: &ConfigAccess, document: &Task) -> Result<()> {
    save_document(
        access,
        "desktop.task.save",
        SelfConfigTarget::Task,
        document,
    )
    .await
}

async fn save_document<T>(
    access: &ConfigAccess,
    operation: &'static str,
    target: SelfConfigTarget,
    document: &T,
) -> Result<()>
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    gents_documents::operations::write::save_whole(
        access,
        operation,
        target,
        document,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await?;
    Ok(())
}

pub async fn prepare_access_review_task_on(
    access: &ConfigAccess,
    node: &str,
    agent: &str,
    preferred: Option<&str>,
) -> Result<gents_session::plugin_approval::workspace::ReviewTaskSelection> {
    use gents_session::plugin_approval::workspace::{default_review_task, review_task_policy};

    let default = default_review_task(node, agent);
    let task_id = preferred.unwrap_or(&default.task_id);
    access.transact_write("desktop.access_review.prepare", |txn| {
        let default = &default;
        Box::pin(async move {
            anyhow::ensure!(
                read_desired_state_record_in_txn(txn, Collection::Agent, node, agent).await?.is_some(),
                "Choose an existing agent before setting workspace permissions."
            );
            let existing =
                read_desired_state_typed_in_txn::<Task>(txn, Collection::Task, node, task_id)
                    .await?;
            let task = match existing {
                Some(task) => task,
                None if preferred.is_none() => {
                    let value = serde_json::to_value(default)?;
                    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                        collection: Collection::Task,
                        add: value.clone(),
                        update: value,
                    }])?;
                    apply_desired_state_plan(txn, &plan, &gents_inference::resolved::ProviderProfilePolicy).await?;
                    default.clone()
                }
                None => anyhow::bail!("The configured access reviewer is missing. Restore its Task in Runtime Settings."),
            };
            review_task_policy(&task, node, task_id, agent, "access-review")?;
            Ok(gents_session::plugin_approval::workspace::ReviewTaskSelection::for_task(&task))
        })
    }).await
}

pub async fn delete_task_on(access: &ConfigAccess, node_did: &str, id: &str) -> Result<usize> {
    super::delete_scoped_document(
        access,
        "desktop.task.delete",
        Collection::Task,
        node_did,
        id,
    )
    .await
}

pub async fn upsert_schedule_on(access: &ConfigAccess, document: &Schedule) -> Result<()> {
    save_document(
        access,
        "desktop.schedule.save",
        SelfConfigTarget::Schedule,
        document,
    )
    .await
}

pub async fn delete_schedule_on(access: &ConfigAccess, node_did: &str, id: &str) -> Result<usize> {
    super::delete_scoped_document(
        access,
        "desktop.schedule.delete",
        Collection::Schedule,
        node_did,
        id,
    )
    .await
}

pub async fn upsert_trigger_on(access: &ConfigAccess, document: &Trigger) -> Result<()> {
    save_document(
        access,
        "desktop.trigger.save",
        SelfConfigTarget::Trigger,
        document,
    )
    .await
}

pub async fn delete_trigger_on(access: &ConfigAccess, node_did: &str, id: &str) -> Result<usize> {
    super::delete_scoped_document(
        access,
        "desktop.trigger.delete",
        Collection::Trigger,
        node_did,
        id,
    )
    .await
}

pub async fn upsert_event_source_on(access: &ConfigAccess, document: &EventSource) -> Result<()> {
    save_document(
        access,
        "desktop.event_source.save",
        SelfConfigTarget::EventSource,
        document,
    )
    .await
}

pub async fn delete_event_source_on(
    access: &ConfigAccess,
    node_did: &str,
    id: &str,
) -> Result<usize> {
    super::delete_scoped_document(
        access,
        "desktop.event_source.delete",
        Collection::EventSource,
        node_did,
        id,
    )
    .await
}
