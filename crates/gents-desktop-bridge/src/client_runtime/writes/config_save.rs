use anyhow::{Context, Result};
use gents_store::config_client::ConfigAccess;

use super::config_delete::confirm_deleted;
use super::ClientRuntime;
use gents_store::client_journal::records::publication;

impl ClientRuntime {
    pub async fn save_agent(
        &self,
        row: &gents_documents::Agent,
        context_patch: Option<&gents_protocol::operations::agent::AgentContextPatch>,
    ) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result = async {
            publication::ensure_recovered(
                self.journal_store(),
                &access,
                self.node_identity.did(),
                &row.node_did,
                &row.agent_did,
            )
            .await?;
            let observer = publication::Observer::new(
                self.journal_store().clone(),
                self.node_identity.did().to_owned(),
                vec![(row.agent_did.clone(), row.node_did.clone())],
            );
            gents_observe::client_operations::upsert_agent_with_publication_on(
                &access,
                row,
                context_patch,
                observer,
                &gents_tools::surface::ToolCeiling::meta_only(),
            )
            .await
        }
        .await;
        self.finish_config_save(result, &row.node_did, "save agent", "agent", &row.agent_did)
            .await
    }

    pub async fn patch_config_components(
        &self,
        node_did: &str,
        patches: &[(
            gents_documents::patch::SelfConfigTarget,
            String,
            gents_documents::patch::SelfConfigPatch,
        )],
    ) -> Result<()> {
        let access = self.operator_access(node_did)?;
        let result = gents_observe::client_operations::patch_components_with_policy_on(
            &access,
            node_did,
            patches,
            Some(&gents_tools::surface::ToolCeiling::meta_only()),
        )
        .await;
        self.finish_config_write(result, node_did, "patch config components")
            .await
    }

    pub async fn read_config_editor(
        &self,
        node_did: &str,
        target: gents_documents::patch::SelfConfigTarget,
        id: &str,
    ) -> Result<gents_observe::client_operations::ConfigEditorDocument> {
        let access = self
            .operator_graphql(node_did)
            .map(ConfigAccess::Graphql)
            .context("Connect this local runtime before editing its configuration.")?;
        gents_observe::client_operations::read_config_editor_on(&access, node_did, target, id).await
    }

    pub async fn read_backend_authentication(
        &self,
        node_did: &str,
        id: &str,
    ) -> Result<(
        gents_observe::client_operations::ConfigEditorRevision,
        gents_documents::InferenceBackend,
    )> {
        let access = self
            .operator_graphql(node_did)
            .map(ConfigAccess::Graphql)
            .context("Connect this local runtime before changing authentication.")?;
        gents_observe::client_operations::read_backend_authentication_on(&access, node_did, id)
            .await
    }

    pub async fn save_backend_authentication(
        &self,
        node_did: &str,
        id: &str,
        revision: &gents_observe::client_operations::ConfigEditorRevision,
        auth: &gents_documents::BackendAuth,
    ) -> Result<()> {
        let access = self
            .operator_graphql(node_did)
            .map(ConfigAccess::Graphql)
            .context("Connect this local runtime before changing authentication.")?;
        gents_observe::client_operations::save_backend_authentication_on(
            &access, node_did, id, revision, auth,
        )
        .await?;
        self.observe_committed_config(node_did, "save backend authentication")
            .await;
        Ok(())
    }

    pub async fn save_config_editor(
        &self,
        node_did: &str,
        target: gents_documents::patch::SelfConfigTarget,
        id: &str,
        revision: &gents_observe::client_operations::ConfigEditorRevision,
        content: &str,
    ) -> Result<Option<gents_observe::client_operations::ConfigEditorDocument>> {
        let access = self
            .operator_graphql(node_did)
            .map(ConfigAccess::Graphql)
            .context("Connect this local runtime before editing its configuration.")?;
        let saved = gents_observe::client_operations::save_config_editor_on(
            &access, node_did, target, id, revision, content,
        )
        .await?;
        self.observe_committed_config(node_did, "save config editor")
            .await;
        Ok(saved)
    }

    pub async fn apply_config_components(
        &self,
        document: &gents_documents::NodeExportConfig,
    ) -> Result<Vec<String>> {
        let access = self.operator_access(&document.node.node_did)?;
        let result = async {
            for agent in &document.agents {
                publication::ensure_recovered(
                    self.journal_store(),
                    &access,
                    self.node_identity.did(),
                    &agent.node_did,
                    &agent.agent_did,
                )
                .await?;
            }
            let bindings = document
                .agents
                .iter()
                .map(|agent| (agent.agent_did.clone(), agent.node_did.clone()))
                .collect();
            let observer = publication::Observer::new(
                self.journal_store().clone(),
                self.node_identity.did().to_owned(),
                bindings,
            );
            gents_observe::client_operations::apply_config_components_with_publication_on(
                &access, document, observer,
            )
            .await
        }
        .await;
        self.finish_config_write(result, &document.node.node_did, "apply config components")
            .await
    }

    pub async fn save_node(&self, row: &gents_documents::Node) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result = gents_observe::client_operations::upsert_node_on(&access, row).await;
        self.finish_config_save(result, &row.node_did, "save node", "node", &row.node_did)
            .await
    }

    pub async fn set_default_agent(&self, node_did: &str, agent_did: &str) -> Result<()> {
        let access = self.operator_access(node_did)?;
        let result =
            gents_observe::client_operations::set_default_agent_on(&access, node_did, agent_did)
                .await;
        self.finish_config_write(result, node_did, "set default agent")
            .await
    }

    pub async fn save_backend(&self, row: &gents_documents::InferenceBackend) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result =
            gents_observe::client_operations::upsert_inference_backend_on(&access, row).await;
        self.finish_config_save(
            result,
            &row.node_did,
            "save backend",
            "backend",
            &row.backend_id,
        )
        .await
    }

    /// Switches a subscription backend between one account and the account
    /// pool. `expected` is the revision the caller last read, when it holds one.
    pub async fn set_backend_rotation(
        &self,
        node_did: &str,
        id: &str,
        expected: Option<&gents_observe::client_operations::ConfigEditorRevision>,
        rotation: gents_inference::backends::rotation::BackendRotation,
    ) -> Result<gents_inference::backends::rotation::RotationOutcome> {
        let access = self.operator_access(node_did)?;
        let result = gents_observe::client_operations::set_backend_rotation_on(
            &access, node_did, id, expected, rotation,
        )
        .await;
        self.finish_config_save(result, node_did, "set backend rotation", "backend", id)
            .await
    }

    pub async fn save_tools(&self, row: &gents_documents::Tools) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result = gents_observe::client_operations::upsert_tools_on(&access, row).await;
        self.finish_config_save(result, &row.node_did, "save tools", "tools", &row.tools_id)
            .await
    }

    pub async fn save_tool_service_registry(
        &self,
        row: &gents_documents::ToolServiceRegistry,
    ) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result =
            gents_observe::client_operations::upsert_tool_service_registry_on(&access, row).await;
        self.finish_config_save(
            result,
            &row.node_did,
            "save tool service registry",
            "tool_service_registry",
            &row.service_id,
        )
        .await
    }

    pub async fn select_agent_model(
        &self,
        node_did: &str,
        agent_did: &str,
        backend_id: &str,
        model_name: &str,
        reasoning_effort: Option<gents_documents::inference_defaults::ReasoningEffort>,
        service_tier: Option<gents_inference::resolved::ServiceTier>,
    ) -> Result<gents_documents::InferenceProfile> {
        let access = self.operator_access(node_did)?;
        let saved = gents_observe::client_operations::select_agent_model_on(
            &access,
            node_did,
            agent_did,
            backend_id,
            model_name,
            reasoning_effort,
            service_tier,
        )
        .await?;
        self.observe_committed_config(node_did, "select agent model")
            .await;
        Ok(saved)
    }

    pub async fn save_inference_profile(
        &self,
        row: &gents_documents::InferenceProfile,
    ) -> Result<Vec<String>> {
        let access = self.operator_access(&row.node_did)?;
        let result =
            gents_observe::client_operations::upsert_inference_profile_on(&access, row).await;
        self.finish_config_save(
            result,
            &row.node_did,
            "save inference profile",
            "inference_profile",
            &row.profile_id,
        )
        .await
    }

    /// A disconnected runtime must not stage its reviewer in the client replica.
    /// Preparing this Task also requires an already available signer; it never
    /// unlocks a runtime identity as a side effect of selecting permissions.
    pub async fn prepare_access_review_task(
        &self,
        node: &str,
        agent: &str,
        preferred: Option<&str>,
    ) -> Result<gents_session::plugin_approval::workspace::ReviewTaskSelection> {
        let access = self.operator_access(node)?;
        gents_observe::client_operations::prepare_access_review_task_on(
            &access, node, agent, preferred,
        )
        .await
    }

    pub async fn save_task(&self, row: &gents_documents::Task) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result = gents_observe::client_operations::upsert_task_on(&access, row).await;
        self.finish_config_save(result, &row.node_did, "save task", "task", &row.task_id)
            .await
    }

    pub async fn save_skill(&self, row: &gents_documents::SkillDocument) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result = gents_observe::client_operations::upsert_skill_on(&access, row).await;
        self.finish_config_save(result, &row.node_did, "save skill", "skill", &row.skill_id)
            .await
    }

    pub async fn save_schedule(&self, row: &gents_documents::Schedule) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result = gents_observe::client_operations::upsert_schedule_on(&access, row).await;
        self.finish_config_save(
            result,
            &row.node_did,
            "save schedule",
            "schedule",
            &row.schedule_id,
        )
        .await
    }

    pub async fn save_trigger(&self, row: &gents_documents::Trigger) -> Result<()> {
        let access = self.operator_access(&row.node_did)?;
        let result = gents_observe::client_operations::upsert_trigger_on(&access, row).await;
        self.finish_config_save(
            result,
            &row.node_did,
            "save trigger",
            "trigger",
            &row.trigger_id,
        )
        .await
    }

    pub async fn save_event_source(&self, document: &gents_documents::EventSource) -> Result<()> {
        let access = self.operator_access(&document.node_did)?;
        let result =
            gents_observe::client_operations::upsert_event_source_on(&access, document).await;
        self.finish_config_write(result, &document.node_did, "save event source")
            .await
    }

    pub async fn delete_event_source(&self, event_source_id: &str, node_did: &str) -> Result<()> {
        let access = self.operator_access(node_did)?;
        let deleted = gents_observe::client_operations::delete_event_source_on(
            &access,
            node_did,
            event_source_id,
        )
        .await;
        let result = confirm_deleted(deleted, "EventSource", "event_source_id", event_source_id);
        self.finish_config_write(result, node_did, "delete event source")
            .await
    }

    async fn finish_config_save<T>(
        &self,
        result: Result<T>,
        node_did: &str,
        action: &str,
        doc_type: &str,
        row_id: &str,
    ) -> Result<T> {
        let value = self.finish_config_write(result, node_did, action).await?;
        tracing::info!(
            target: "gents_desktop_core::writes",
            doc_type,
            row_id = %row_id,
            "desktop write saved"
        );
        Ok(value)
    }

    async fn finish_config_write<T>(
        &self,
        result: Result<T>,
        node_did: &str,
        action: &str,
    ) -> Result<T> {
        match result {
            Ok(value) => {
                self.observe_committed_config(node_did, action).await;
                self.clear_mutation_error();
                Ok(value)
            }
            Err(error) => {
                let error = self.describe_owner_tools_refusal(node_did, error);
                Err(self.record_mutation_error(action, error))
            }
        }
    }

    fn describe_owner_tools_refusal(&self, node_did: &str, error: anyhow::Error) -> anyhow::Error {
        let Some(refusal) =
            gents_protocol::operations::agent::OwnerToolsRefusal::in_chain(error.as_ref())
        else {
            return error;
        };
        let held_by = self.owner_tools_holder(node_did, &refusal.runtime_owner_did);
        let bridge = gents_store::client_error::BridgeError::owner_tools_refusal(refusal, &held_by);
        error.context(bridge)
    }

    fn owner_tools_holder(&self, node_did: &str, owner_did: &str) -> String {
        if self.node_identity.did() == owner_did {
            return "this desktop app".to_owned();
        }
        if let Ok(Some(connection)) = self.connection_for_write(node_did) {
            if let Some(home) = connection.local_node_home.as_deref() {
                if let Some(path) = gents_service::home_state::cli_identity_dir_for(
                    std::path::Path::new(home),
                    owner_did,
                ) {
                    return format!("the CLI identity at {}", path.display());
                }
            }
        }
        "an unidentified holder".to_owned()
    }
}
