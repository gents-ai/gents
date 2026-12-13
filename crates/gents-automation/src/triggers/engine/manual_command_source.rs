//! Manual command-Task trigger source: watches governed `CommandTaskRun`
//! documents bound to this Node, atomically claims each pending run through
//! Lean `Triggers.CommandRun.manualClaimDecision`, and dispatches it to the
//! shared command runner in `TriggerEngine`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::watch;
use nuclei::sync::CancellationToken;

use crate::triggers::engine::command::{
    boot_recovery_decision, manual_claim_decision, BootRecoveryDecision, ManualClaimDecision,
    ManualCommandRunTarget, ManualRunState, ManualTaskState,
};
use crate::triggers::engine::{FireIntent, FireResult, TriggerSource};
use crate::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_documents::automation::resolved_task_from;
use gents_documents::task_delivery::TriggerKind;
use gents_documents::{
    ensure_single_updated_command_task_run, read_desired_state_typed_in_txn, ConcurrencyMode, Task,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

const MANUAL_COMMAND_FALLBACK_POLL: Duration = Duration::from_secs(30);
const MANUAL_COMMAND_BATCH_LIMIT: u64 = 64;
const MANUAL_COMMAND_OBSERVED_COLLECTIONS: &[&str] =
    &[gents_protocol::schemas::COMMAND_TASK_RUN_NAME];
const INTERRUPTED_ON_RESTART: &str = "runtime restarted while command Task run was in progress";

#[derive(Debug, Clone)]
struct PendingRun {
    doc_id: String,
    run_id: String,
    created_at: String,
}

enum ClaimOutcome {
    Ignore,
    Failed,
    Claimed { task: Box<Task>, started_at: String },
}

enum LoadedTask {
    Missing,
    Disabled,
    NotCommand,
    EnabledCommand(Box<Task>),
}

impl LoadedTask {
    fn state(&self) -> ManualTaskState {
        match self {
            Self::Missing => ManualTaskState::Missing,
            Self::Disabled => ManualTaskState::Disabled,
            Self::NotCommand => ManualTaskState::NotCommand,
            Self::EnabledCommand(_) => ManualTaskState::EnabledCommand,
        }
    }

    fn failure_reason(&self, task_id: &str, local_did: &str) -> String {
        match self {
            Self::Missing => format!("task {task_id} was not found under node {local_did}"),
            Self::Disabled => format!("Task {task_id} is disabled"),
            Self::NotCommand => format!("Task {task_id} is not a command Task"),
            Self::EnabledCommand(_) => format!("Task {task_id} could not be claimed"),
        }
    }
}

async fn resolve_local_node_doc_id_for(
    node: &Arc<EmbeddedNode>,
    local_did: &str,
) -> anyhow::Result<Option<String>> {
    use gents_protocol::document_query::{fields::node as fields, rows, Filter, Query, Selection};
    let actor = identity::Did::new(local_did)?;
    let rendered = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::NODE_DID, local_did))
        .limit(2)
        .render();
    let response = ConfigAccess::local_as(node.clone(), actor)
        .read(&rendered)
        .await?;
    let matched = rows(&response, gents_protocol::schemas::NODE_NAME);
    anyhow::ensure!(
        matched.len() <= 1,
        "multiple Node documents found for {local_did}"
    );
    Ok(matched
        .first()
        .and_then(|row| row["_docID"].as_str())
        .map(ToOwned::to_owned))
}

/// On runtime startup, transitions any orphaned `running` `CommandTaskRun` rows
/// bound to this Node's physical `Node` document to `interrupted` through Lean
/// `Triggers.CommandRun.bootRecoveryDecision`. An orphaned `running` row
/// belonged to a prior runtime incarnation, so no active runtime instance owns
/// it or can record its result anymore.
pub async fn recover_orphaned_command_task_runs(
    node: &Arc<EmbeddedNode>,
    local_did: &str,
) -> anyhow::Result<usize> {
    use gents_protocol::document_query::{
        fields::command_task_run as fields, rows, Filter, Query, Selection,
    };
    let Some(local_node_doc_id) = resolve_local_node_doc_id_for(node, local_did).await? else {
        return Ok(0);
    };
    let actor = identity::Did::new(local_did)?;
    let mut recovered = 0usize;
    loop {
        let query = Query::select(Selection::doc_id())
            .filter(
                Filter::eq(fields::NODE_DID, local_did)
                    .and(Filter::eq(fields::NODE_ID, &local_node_doc_id))
                    .and(Filter::eq(fields::STATE, ManualRunState::Running.as_str())),
            )
            .limit(MANUAL_COMMAND_BATCH_LIMIT)
            .render();
        let response = ConfigAccess::local_as(node.clone(), actor.clone())
            .read(&query)
            .await?;
        let doc_ids = rows(&response, gents_protocol::schemas::COMMAND_TASK_RUN_NAME)
            .iter()
            .filter_map(|row| row["_docID"].as_str().map(ToOwned::to_owned))
            .collect::<Vec<_>>();
        if doc_ids.is_empty() {
            break;
        }
        let mut batch_recovered = 0usize;
        for doc_id in &doc_ids {
            if recover_single_running_run(node, &actor, local_did, &local_node_doc_id, doc_id)
                .await?
            {
                batch_recovered += 1;
            }
        }
        recovered += batch_recovered;
        if batch_recovered == 0 || (doc_ids.len() as u64) < MANUAL_COMMAND_BATCH_LIMIT {
            break;
        }
    }
    Ok(recovered)
}

async fn recover_single_running_run(
    node: &Arc<EmbeddedNode>,
    actor: &identity::Did,
    local_did: &str,
    local_node_doc_id: &str,
    doc_id: &str,
) -> anyhow::Result<bool> {
    let doc_id = doc_id.to_owned();
    let local_did = local_did.to_owned();
    let local_node_doc_id = local_node_doc_id.to_owned();
    ConfigAccess::transact_local_write(
        node,
        Some(actor.clone()),
        "manual_command.boot_recovery",
        |txn| {
            let doc_id = doc_id.clone();
            let local_did = local_did.clone();
            let local_node_doc_id = local_node_doc_id.clone();
            Box::pin(async move {
                use gents_protocol::document_query::{
                    fields::command_task_run as fields, rows, Filter, Input, Query, Selection,
                    Update,
                };
                let read = Query::select(
                    Selection::doc_id()
                        .field(fields::NODE_ID)
                        .field(fields::NODE_DID)
                        .field(fields::STATE),
                )
                .filter(Filter::eq(fields::DOC_ID, &doc_id))
                .limit(2)
                .render();
                let response = txn
                    .execute_with_variables(&read.document, &read.variables)
                    .await?;
                let Some(row) =
                    rows(&response, gents_protocol::schemas::COMMAND_TASK_RUN_NAME).first()
                else {
                    return Ok::<_, anyhow::Error>(false);
                };
                let Some(state) = row["state"].as_str().and_then(ManualRunState::parse) else {
                    return Ok(false);
                };
                let matches_local_node = row["node_did"].as_str() == Some(local_did.as_str())
                    && row["_nodeID"].as_str() == Some(local_node_doc_id.as_str());
                if boot_recovery_decision(state, matches_local_node)
                    != BootRecoveryDecision::MarkInterrupted
                {
                    return Ok(false);
                }
                let finished_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
                let update = Update::doc(
                    &doc_id,
                    Input::new()
                        .set(fields::STATE, ManualRunState::Interrupted.as_str())
                        .set(fields::ERROR, INTERRUPTED_ON_RESTART)
                        .set(fields::FINISHED_AT, &finished_at),
                )
                .render();
                let updated = txn
                    .execute_with_variables(&update.document, &update.variables)
                    .await?;
                if let Err(error) = ensure_single_updated_command_task_run(
                    &updated,
                    &doc_id,
                    "recover_orphaned_command_task_run",
                ) {
                    tracing::warn!(%doc_id, %error, "orphaned CommandTaskRun recovery skipped");
                    return Ok(false);
                }
                Ok(true)
            })
        },
    )
    .await
}

pub struct ManualCommandSource {
    snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    snapshot_open: bool,
    node: Arc<EmbeddedNode>,
    subscription: Option<gents_store::subscription_source::ChangeSubscription>,
    subscription_initialized: bool,
    local_node_doc_id: Option<String>,
    fallback_poll: Duration,
    cancel: CancellationToken,
}

impl ManualCommandSource {
    pub fn new(
        snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
        node: Arc<EmbeddedNode>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            snapshot_rx,
            snapshot_open: true,
            node,
            subscription: None,
            subscription_initialized: false,
            local_node_doc_id: None,
            fallback_poll: MANUAL_COMMAND_FALLBACK_POLL,
            cancel,
        }
    }

    fn ensure_subscription(&mut self) {
        if self.subscription_initialized {
            return;
        }
        self.subscription_initialized = true;
        match gents_store::subscription_source::subscribe_collections(
            &self.node,
            MANUAL_COMMAND_OBSERVED_COLLECTIONS.iter().copied(),
        ) {
            Ok(subscription) => self.subscription = Some(subscription),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "manual command source change subscription unavailable; using fallback poll"
                );
            }
        }
    }

    async fn resolve_local_node_doc_id(
        &mut self,
        local_did: &str,
    ) -> anyhow::Result<Option<String>> {
        if let Some(doc_id) = &self.local_node_doc_id {
            return Ok(Some(doc_id.clone()));
        }
        let doc_id = resolve_local_node_doc_id_for(&self.node, local_did).await?;
        if let Some(doc_id) = &doc_id {
            self.local_node_doc_id = Some(doc_id.clone());
        }
        Ok(doc_id)
    }

    async fn load_pending_runs(
        &self,
        local_did: &str,
        local_node_doc_id: &str,
    ) -> anyhow::Result<Vec<PendingRun>> {
        use gents_protocol::document_query::{
            fields::command_task_run as fields, rows, Filter, Query, Selection,
        };
        let actor = identity::Did::new(local_did)?;
        let rendered = Query::select(
            Selection::doc_id()
                .field(fields::RUN_ID)
                .field(fields::CREATED_AT),
        )
        .filter(
            Filter::eq(fields::NODE_DID, local_did)
                .and(Filter::eq(fields::NODE_ID, local_node_doc_id))
                .and(Filter::eq(fields::STATE, ManualRunState::Pending.as_str())),
        )
        .limit(MANUAL_COMMAND_BATCH_LIMIT)
        .render();
        let response = ConfigAccess::local_as(self.node.clone(), actor)
            .read(&rendered)
            .await?;
        let mut pending = rows(&response, gents_protocol::schemas::COMMAND_TASK_RUN_NAME)
            .iter()
            .filter_map(|row| {
                Some(PendingRun {
                    doc_id: row["_docID"].as_str()?.to_owned(),
                    run_id: row["run_id"].as_str()?.to_owned(),
                    created_at: row["created_at"].as_str().unwrap_or_default().to_owned(),
                })
            })
            .collect::<Vec<_>>();
        pending.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then(a.run_id.cmp(&b.run_id))
        });
        Ok(pending)
    }

    async fn claim_pending_run(
        &self,
        local_did: &str,
        local_node_doc_id: &str,
        pending: &PendingRun,
    ) -> anyhow::Result<ClaimOutcome> {
        let actor = identity::Did::new(local_did)?;
        let doc_id = pending.doc_id.clone();
        let local_did = local_did.to_owned();
        let local_node_doc_id = local_node_doc_id.to_owned();
        ConfigAccess::transact_local_write(&self.node, Some(actor), "manual_command.claim", |txn| {
            let doc_id = doc_id.clone();
            let local_did = local_did.clone();
            let local_node_doc_id = local_node_doc_id.clone();
            Box::pin(
                async move { claim_in_txn(txn, &doc_id, &local_did, &local_node_doc_id).await },
            )
        })
        .await
    }

    async fn wait_for_change(&mut self) -> bool {
        let mut fallback = std::pin::pin!(nuclei::time::sleep(self.fallback_poll));
        nuclei::select! {
            biased;
            _ = self.cancel.cancelled() => false,
            changed = self.snapshot_rx.changed(), if self.snapshot_open => {
                if changed.is_err() {
                    self.snapshot_open = false;
                }
                self.local_node_doc_id = None;
                true
            }
            batch = recv_subscription(&mut self.subscription), if self.subscription.is_some() => {
                match batch {
                    Some(batch) => {
                        if batch.resync_required {
                            self.local_node_doc_id = None;
                        }
                        true
                    }
                    None => {
                        self.subscription = None;
                        self.local_node_doc_id = None;
                        true
                    }
                }
            }
            _ = fallback.as_mut() => true,
        }
    }
}

async fn recv_subscription(
    subscription: &mut Option<gents_store::subscription_source::ChangeSubscription>,
) -> Option<events::DocumentChangeBatch> {
    let sub = subscription.as_mut()?;
    sub.recv().await
}

async fn claim_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    doc_id: &str,
    local_did: &str,
    local_node_doc_id: &str,
) -> anyhow::Result<ClaimOutcome> {
    use gents_protocol::document_query::{
        fields::command_task_run as fields, rows, Filter, Input, Query, Selection, Update,
    };
    let read = Query::select(
        Selection::doc_id()
            .field(fields::NODE_ID)
            .field(fields::NODE_DID)
            .field(fields::TASK_ID)
            .field(fields::STATE),
    )
    .filter(Filter::eq(fields::DOC_ID, doc_id))
    .limit(2)
    .render();
    let response = txn
        .execute_with_variables(&read.document, &read.variables)
        .await?;
    let Some(row) = rows(&response, gents_protocol::schemas::COMMAND_TASK_RUN_NAME).first() else {
        return Ok(ClaimOutcome::Ignore);
    };
    let Some(run_state) = row["state"].as_str().and_then(ManualRunState::parse) else {
        return Ok(ClaimOutcome::Ignore);
    };
    let matches_local_node = row["node_did"].as_str() == Some(local_did)
        && row["_nodeID"].as_str() == Some(local_node_doc_id);
    let task_id = row["task_id"].as_str().unwrap_or_default();
    let loaded = if matches_local_node && run_state == ManualRunState::Pending {
        load_task_state_in_txn(txn, local_did, task_id).await?
    } else {
        LoadedTask::Missing
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    match (
        manual_claim_decision(run_state, matches_local_node, loaded.state()),
        loaded,
    ) {
        (ManualClaimDecision::Fail, loaded) => {
            let reason = loaded.failure_reason(task_id, local_did);
            let update = Update::doc(
                doc_id,
                Input::new()
                    .set(fields::STATE, ManualRunState::Failed.as_str())
                    .set(fields::ERROR, reason)
                    .set(fields::FINISHED_AT, &now),
            )
            .render();
            let updated = txn
                .execute_with_variables(&update.document, &update.variables)
                .await?;
            if let Err(error) =
                ensure_single_updated_command_task_run(&updated, doc_id, "fail_pending_command_run")
            {
                tracing::warn!(%doc_id, %error, "manual command fail update wrote no row");
                return Ok(ClaimOutcome::Ignore);
            }
            Ok(ClaimOutcome::Failed)
        }
        (ManualClaimDecision::ClaimAndRun, LoadedTask::EnabledCommand(task)) => {
            let update = Update::doc(
                doc_id,
                Input::new()
                    .set(fields::STATE, ManualRunState::Running.as_str())
                    .set(fields::STARTED_AT, &now),
            )
            .render();
            let updated = txn
                .execute_with_variables(&update.document, &update.variables)
                .await?;
            if let Err(error) =
                ensure_single_updated_command_task_run(&updated, doc_id, "claim_command_run")
            {
                tracing::warn!(%doc_id, %error, "manual command claim wrote no row; skipping launch");
                return Ok(ClaimOutcome::Ignore);
            }
            Ok(ClaimOutcome::Claimed {
                task,
                started_at: now,
            })
        }
        _ => Ok(ClaimOutcome::Ignore),
    }
}

async fn load_task_state_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    task_id: &str,
) -> anyhow::Result<LoadedTask> {
    let Some(task) =
        read_desired_state_typed_in_txn::<Task>(txn, Collection::Task, node_did, task_id).await?
    else {
        return Ok(LoadedTask::Missing);
    };
    if !task.enabled {
        return Ok(LoadedTask::Disabled);
    }
    if task.command.is_none() {
        return Ok(LoadedTask::NotCommand);
    }
    Ok(LoadedTask::EnabledCommand(Box::new(task)))
}

fn build_fire_intent(
    node: Arc<EmbeddedNode>,
    local_did: String,
    pending: PendingRun,
    task: &Task,
    started_at: String,
) -> FireIntent {
    let run_id = pending.run_id.clone();
    let run_doc_id = pending.doc_id.clone();
    FireIntent {
        trigger_id: None,
        trigger_kind: TriggerKind::Manual,
        task: resolved_task_from(task),
        concurrency: ConcurrencyMode::Parallel,
        event_vars: serde_json::json!({
            "fired_at": started_at,
            "trigger_id": serde_json::Value::Null,
            "trigger_kind": "manual",
        }),
        doc_vars: None,
        correlation: None,
        group_vars: None,
        trigger_context: None,
        args_vars: None,
        durable_fire_key: format!("manual-command:{}", pending.run_id),
        pre_materialized_request_id: None,
        event_source_generation: None,
        manual_command_run: Some(ManualCommandRunTarget {
            run_id: pending.run_id,
            run_doc_id: pending.doc_id,
        }),
        on_result: Box::new(move |result| {
            let error = match result {
                FireResult::Errored { error } | FireResult::Rejected { error } => Some(error),
                _ => None,
            };
            if let Some(error) = error {
                let finished_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
                nuclei::spawn(async move {
                    if let Err(record_err) = gents_documents::fail_manual_command_run(
                        &node,
                        &local_did,
                        &run_doc_id,
                        &error,
                        &finished_at,
                    )
                    .await
                    {
                        tracing::warn!(
                            %run_id,
                            %run_doc_id,
                            %record_err,
                            "failed to record rejected manual command Task run"
                        );
                    }
                })
                .detach();
            }
        }),
    }
}

impl TriggerSource for ManualCommandSource {
    fn next_fire(&mut self) -> Pin<Box<dyn Future<Output = Option<FireIntent>> + Send + '_>> {
        Box::pin(async move {
            self.ensure_subscription();
            loop {
                if self.cancel.is_cancelled() {
                    return None;
                }
                let local_did = self.snapshot_rx.borrow().local_did.clone();
                let local_node_doc_id = match self.resolve_local_node_doc_id(&local_did).await {
                    Ok(Some(doc_id)) => doc_id,
                    Ok(None) => {
                        if !self.wait_for_change().await {
                            return None;
                        }
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "manual command source failed to resolve local Node");
                        if !self.wait_for_change().await {
                            return None;
                        }
                        continue;
                    }
                };
                let pending_runs = match self
                    .load_pending_runs(&local_did, &local_node_doc_id)
                    .await
                {
                    Ok(runs) => runs,
                    Err(error) => {
                        tracing::warn!(%error, "manual command source failed to query pending runs");
                        if !self.wait_for_change().await {
                            return None;
                        }
                        continue;
                    }
                };
                for pending in pending_runs {
                    match self
                        .claim_pending_run(&local_did, &local_node_doc_id, &pending)
                        .await
                    {
                        Ok(ClaimOutcome::Claimed { task, started_at }) => {
                            return Some(build_fire_intent(
                                self.node.clone(),
                                local_did,
                                pending,
                                &task,
                                started_at,
                            ));
                        }
                        Ok(ClaimOutcome::Ignore | ClaimOutcome::Failed) => {}
                        Err(error) => {
                            tracing::warn!(
                                run_id = %pending.run_id,
                                %error,
                                "manual command source failed to claim CommandTaskRun"
                            );
                        }
                    }
                }
                if !self.wait_for_change().await {
                    return None;
                }
            }
        })
    }
}

#[cfg(test)]
mod tenant_decode_tests {
    use super::*;
    use gents_documents::test_support::{AdmitAllProfiles, SignedHome};
    use gents_documents::{
        apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
    };
    use gents_store::identity::{create_tenant, KeyIdentity, NodeIdentity};
    use serde_json::json;

    #[nuclei::test]
    async fn load_task_state_in_txn_decodes_tenant_tagged_command_task() -> anyhow::Result<()> {
        let home = SignedHome::start(
            "tenant-manual-command-task-decode",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let node_did = home.node_did().to_owned();
        let owner_a = KeyIdentity::generate()?;
        let _tenant = create_tenant(
            &home.user_access,
            &home.node_access(),
            &node_did,
            "tenant-a",
            "Tenant A",
            owner_a.did(),
            false,
        )
        .await?;
        let owner_a_access = home.store.client_access(&owner_a);

        let task = json!({
            "node_did": node_did,
            "tenant_id": "tenant-a",
            "task_id": "tenant-cmd",
            "agent_did": "",
            "prompt_template": "",
            "command": {"argv": ["echo", "ok"]}
        });
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::Task,
            add: task.clone(),
            update: task,
        }])?;
        home.node_access()
            .transact_write("test.manual_cmd_tenant.seed", |txn| {
                let plan = &plan;
                Box::pin(
                    async move { apply_desired_state_plan(txn, plan, &AdmitAllProfiles).await },
                )
            })
            .await?;

        let loaded = owner_a_access
            .transact_readonly("test.manual_cmd_tenant.read", |txn| {
                let node_did = node_did.as_str();
                Box::pin(async move { load_task_state_in_txn(txn, node_did, "tenant-cmd").await })
            })
            .await?;
        match loaded {
            LoadedTask::EnabledCommand(task) => {
                assert_eq!(task.task_id, "tenant-cmd");
                assert_eq!(
                    task.command.as_ref().map(|cmd| cmd.argv.as_slice()),
                    Some(&["echo".to_owned(), "ok".to_owned()][..])
                );
            }
            _ => panic!("expected tenant-tagged command Task to decode as EnabledCommand"),
        }

        home.store.node.shutdown().await?;
        Ok(())
    }
}
