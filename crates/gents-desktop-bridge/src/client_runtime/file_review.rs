use super::bootstrap::normalize_required;
use super::ClientRuntime;
use anyhow::{Context, Result};
use gents_protocol::file_changes::ToolFileChanges;
use gents_protocol::session_review::{ReviewUndoRequest, ReviewUndone, SessionReview};
use gents_store::config_client::ConfigAccess;

mod inventory;

impl ClientRuntime {
    pub async fn session_review(&self, node_did: &str, session_id: &str) -> Result<SessionReview> {
        let node_did = normalize_required("node_did", node_did)?;
        let session_id = normalize_required("session_id", session_id)?;
        gents_observe::session_review::load_session_review(
            &self.review_access(node_did)?,
            node_did,
            session_id,
        )
        .await
    }

    pub async fn undo_reviewed_file(&self, request: &ReviewUndoRequest) -> Result<ReviewUndone> {
        let node_did = normalize_required("node_did", &request.node_did)?;
        let on_this_device = self
            .runtime_connections()
            .iter()
            .find(|connection| connection.node_did == node_did)
            .is_some_and(|connection| {
                gents_observe::client_runtime::hosted_runtime_home(connection).is_ok()
            });
        gents_observe::session_review::undo::undo_file(
            &self.review_access(node_did)?,
            on_this_device,
            request,
        )
        .await
    }

    fn review_access(&self, node_did: &str) -> Result<ConfigAccess> {
        Ok(ConfigAccess::Graphql(
            self.operator_observation_graphql(node_did)
                .context("Connect to the runtime to read recorded file versions.")?,
        ))
    }

    pub async fn tool_file_changes(
        &self,
        node_did: &str,
        session_id: &str,
        request_id: &str,
        tool_call_doc_id: &str,
        retry_id: Option<&str>,
    ) -> Result<Option<ToolFileChanges>> {
        let node_did = normalize_required("node_did", node_did)?;
        let session_id = normalize_required("session_id", session_id)?;
        let request_id = normalize_required("request_id", request_id)?;
        let tool_call_doc_id = normalize_required("tool_call_doc_id", tool_call_doc_id)?;
        retry_id.map(uuid::Uuid::parse_str).transpose()?;
        gents_observe::client_file_review::tool_file_changes_on(
            &self.review_access(node_did)?,
            node_did,
            session_id,
            request_id,
            tool_call_doc_id,
        )
        .await
    }
}
