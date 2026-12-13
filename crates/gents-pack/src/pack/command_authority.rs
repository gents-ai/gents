//! A command Task runs host code on the node each time its Trigger fires, so a
//! pack that brings one, or changes one's command, installs only with the
//! operator's `--grant-authority`.

use anyhow::Result;

use gents_documents::{PackConfig, Task};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

use crate::pack::PreparedDocumentPackInstall;

/// Refuses, before anything is written, an install of `prepared` without the
/// grant when it brings a command Task the node does not already run under the
/// same `task_id`. Every install route calls it: the operator's local and
/// hosted installs and an Agent's self-config install, whose grant is the
/// pack authority it holds.
pub async fn require_command_task_grant(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
    prepared: &PreparedDocumentPackInstall,
    grant_authority: bool,
) -> Result<()> {
    if grant_authority {
        return Ok(());
    }
    let unapproved = command_tasks_needing_grant(access, owner, prepared).await?;
    anyhow::ensure!(
        unapproved.is_empty(),
        "{coordinate} ships command Tasks ({}) that run host commands on this node each time their Triggers fire, with no agent in between. Nothing was installed. Install it with --grant-authority to allow that",
        unapproved.join(", ")
    );
    Ok(())
}

/// The `task_id`s of the command Tasks `prepared` and its dependencies bring
/// that the node does not already run with the same command: what an install
/// without the grant refuses and what a preview lists.
pub async fn command_tasks_needing_grant(
    access: &ConfigAccess,
    owner: &str,
    prepared: &PreparedDocumentPackInstall,
) -> Result<Vec<String>> {
    let configs = std::iter::once(&prepared.config)
        .chain(
            prepared
                .dependencies
                .iter()
                .map(|dependency| &dependency.config),
        )
        .collect::<Vec<_>>();
    unapproved_command_tasks(access, owner, &configs).await
}

/// The command Tasks among `configs` whose command the node does not already
/// run under the same `task_id`: each needs the operator's grant.
async fn unapproved_command_tasks(
    access: &ConfigAccess,
    owner: &str,
    configs: &[&PackConfig],
) -> Result<Vec<String>> {
    let shipped = configs
        .iter()
        .flat_map(|config| &config.tasks)
        .filter(|task| task.command.is_some())
        .cloned()
        .collect::<Vec<_>>();
    if shipped.is_empty() {
        return Ok(Vec::new());
    }
    access
        .transact_readonly("pack.command_tasks", |txn| {
            let shipped = &shipped;
            Box::pin(async move {
                let mut unapproved = Vec::new();
                for task in shipped {
                    let stored = gents_documents::read_desired_state_typed_scoped_in_txn::<Task>(
                        txn,
                        Collection::Task,
                        owner,
                        gents_store::identity::DEFAULT_TENANT_ID,
                        &task.task_id,
                    )
                    .await?;
                    if stored.and_then(|stored| stored.command) != task.command {
                        unapproved.push(task.task_id.clone());
                    }
                }
                Ok::<_, anyhow::Error>(unapproved)
            })
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_documents::test_support::{AdmitAllProfiles, SignedHome};
    use gents_documents::{
        apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
    };
    use serde_json::json;

    #[nuclei::test]
    async fn tenant_command_task_does_not_approve_node_tier_pack_command() -> Result<()> {
        let home = SignedHome::start(
            "pack-command-authority-tenant-scope",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let owner = home.node_did().to_owned();
        let (_owner_a, _owner_a_access, _tenant) = home
            .create_tenant_with_shared_backend("tenant-a", "backend", &AdmitAllProfiles)
            .await?;
        let tenant_task = json!({
            "node_did": owner,
            "tenant_id": "tenant-a",
            "task_id": "shipped-cmd",
            "agent_did": "",
            "prompt_template": "",
            "command": {"argv": ["echo", "hi"]}
        });
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::Task,
            add: tenant_task.clone(),
            update: tenant_task,
        }])?;
        home.node_access()
            .transact_write("test.command_authority.seed_tenant_task", |txn| {
                let plan = &plan;
                Box::pin(
                    async move { apply_desired_state_plan(txn, plan, &AdmitAllProfiles).await },
                )
            })
            .await?;

        let shipped: Task = serde_json::from_value(json!({
            "node_did": owner,
            "task_id": "shipped-cmd",
            "agent_did": "",
            "prompt_template": "",
            "command": {"argv": ["echo", "hi"]}
        }))?;
        let mut config = PackConfig::default();
        config.tasks.push(shipped);

        let unapproved = unapproved_command_tasks(&home.node_access(), &owner, &[&config]).await?;
        assert_eq!(unapproved, vec!["shipped-cmd".to_owned()]);

        home.store.node.shutdown().await?;
        Ok(())
    }
}
