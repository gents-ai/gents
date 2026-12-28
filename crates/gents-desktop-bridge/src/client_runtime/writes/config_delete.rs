use std::sync::RwLock as StdRwLock;

use anyhow::Result;

use super::ClientRuntime;
use gents_documents::operations::delete;
use gents_documents::patch::SelfConfigTarget;
use gents_observe::client_projection::observe::ObservedStore;
use gents_observe::client_projection::store::{ClientStore, ClientStoreRows};
use gents_session::operations::document;
use gents_store::client_error::delete_operation_failure;

#[cfg(test)]
mod tests;

impl ClientRuntime {
    pub async fn delete_skill(&self, skill_id: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::Skill,
            "delete skill",
            skill_id,
            source_node_did,
            |rows| {
                rows.skills
                    .retain(|row| row.skill_id != skill_id || row.node_did != source_node_did)
            },
        )
        .await
    }

    pub async fn delete_task(&self, task_id: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::Task,
            "delete task",
            task_id,
            source_node_did,
            |rows| rows.tasks.retain(|row| row.task_id != task_id),
        )
        .await
    }

    pub async fn delete_schedule(&self, schedule_id: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::Schedule,
            "delete schedule",
            schedule_id,
            source_node_did,
            |rows| rows.schedules.retain(|row| row.schedule_id != schedule_id),
        )
        .await
    }

    pub async fn delete_trigger(&self, trigger_id: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::Trigger,
            "delete trigger",
            trigger_id,
            source_node_did,
            |rows| rows.triggers.retain(|row| row.trigger_id != trigger_id),
        )
        .await
    }

    pub async fn delete_event_source(
        &self,
        event_source_id: &str,
        source_node_did: &str,
    ) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::EventSource,
            "delete event source",
            event_source_id,
            source_node_did,
            |rows| {
                rows.event_sources
                    .retain(|row| row.event_source_id != event_source_id)
            },
        )
        .await
    }

    pub async fn delete_inference_backend(
        &self,
        backend_id: &str,
        source_node_did: &str,
    ) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::InferenceBackend,
            "delete inference backend",
            backend_id,
            source_node_did,
            |rows| {
                rows.inference_backends
                    .retain(|row| row.backend_id != backend_id)
            },
        )
        .await
    }

    pub async fn delete_inference_profile(
        &self,
        profile_id: &str,
        source_node_did: &str,
    ) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::InferenceProfile,
            "delete inference profile",
            profile_id,
            source_node_did,
            |rows| {
                rows.inference_profiles
                    .retain(|row| row.profile_id != profile_id)
            },
        )
        .await
    }

    pub async fn delete_tools(&self, tools_id: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::Tools,
            "delete tools",
            tools_id,
            source_node_did,
            |rows| {
                rows.tools
                    .retain(|row| row.tools_id != tools_id || row.node_did != source_node_did)
            },
        )
        .await
    }

    pub async fn delete_tool_service(&self, service_id: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::ToolServiceRegistry,
            "delete tool service",
            service_id,
            source_node_did,
            |rows| {
                rows.tool_service_registries
                    .retain(|row| row.service_id != service_id)
            },
        )
        .await
    }

    pub async fn delete_agent(&self, agent_did: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::Agent,
            "delete agent",
            agent_did,
            source_node_did,
            |rows| {
                rows.agents
                    .retain(|row| row.agent_did != agent_did || row.node_did != source_node_did)
            },
        )
        .await
    }

    pub async fn delete_context(&self, context_id: &str, source_node_did: &str) -> Result<()> {
        self.delete_document(
            SelfConfigTarget::AgentContext,
            "delete context",
            context_id,
            source_node_did,
            |rows| rows.contexts.retain(|row| row.context_id != context_id),
        )
        .await
    }

    async fn delete_document(
        &self,
        target: SelfConfigTarget,
        action: &str,
        id: &str,
        source_node_did: &str,
        prune: impl FnOnce(&mut ClientStoreRows),
    ) -> Result<()> {
        let access = self.operator_access(source_node_did)?;
        if let Err(error) = document::delete(&access, source_node_did, target, id).await {
            let next = delete::recovery(&error, target).map(|recovery| recovery.next_call);
            return Err(self.record_mutation_error(action, delete_operation_failure(error, next)));
        }
        let refresh_result = self.refresh_node(source_node_did).await;
        complete_confirmed_delete(
            self.stores.ensure(source_node_did).as_ref(),
            &self.last_mutation_error,
            refresh_result,
            action,
            id,
            prune,
        );
        Ok(())
    }
}

fn complete_confirmed_delete(
    store: &ObservedStore,
    last_mutation_error: &StdRwLock<Option<String>>,
    refresh_result: Result<crate::client_runtime::StoreRefresh>,
    action: &str,
    row_id: &str,
    prune: impl FnOnce(&mut ClientStoreRows),
) {
    match refresh_result {
        Ok(_) => {
            *last_mutation_error
                .write()
                .expect("mutation error lock poisoned") = None;
        }
        Err(error) => {
            let warning =
                format!("{action} succeeded, but refreshing the source snapshot failed: {error}");
            *last_mutation_error
                .write()
                .expect("mutation error lock poisoned") = Some(warning);
            tracing::warn!(
                target: "gents_desktop_core::writes",
                action = %action,
                row_id = %row_id,
                error = %error,
                "desktop write saved, but refreshing the source snapshot failed"
            );
        }
    }

    let mut rows = store.snapshot().to_rows();
    prune(&mut rows);
    store.replace_snapshot(ClientStore::from_rows(rows));

    tracing::info!(
        target: "gents_desktop_core::writes",
        action = %action,
        row_id = %row_id,
        "desktop write saved"
    );
}
