use super::*;
use crate::call::lifecycle::ToolCallLifecycle;
use gents_protocol::tool_call::ToolCallState;
use gents_session::request::streaming::AcceptedToolCall;

/// Where in a tool call's life the store failed (Lean `PersistenceStage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolPersistenceStage {
    Dispatch,
    Result,
}

/// Lean `ToolDispatch.persistenceFailureAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPersistenceAction {
    DenyRetryable,
    ReportUnstoredResult,
    Terminate,
}

pub fn tool_persistence_action(
    stage: ToolPersistenceStage,
    error: &anyhow::Error,
) -> ToolPersistenceAction {
    match (
        stage,
        gents_store::config_client::is_classified_transaction_conflict(error),
    ) {
        (ToolPersistenceStage::Dispatch, true) => ToolPersistenceAction::DenyRetryable,
        (ToolPersistenceStage::Result, true) => ToolPersistenceAction::ReportUnstoredResult,
        (_, false) => ToolPersistenceAction::Terminate,
    }
}

impl DefraSessionHook {
    /// Refuse this one call: settle its row from what the store holds, then
    /// tell the model it may call again. A row the store already settled stays
    /// as it is.
    pub(in crate::call::hook) async fn deny_retryable(
        &self,
        tool_name: &str,
        accepted: Option<&AcceptedToolCall>,
    ) -> ToolCallHookAction {
        let payload = json_string(json!({
            "ok": false,
            "failure_class": "service_unavailable",
            "code": "store_busy",
            "path": "/",
            "message": "the store was busy and this call was not run; call it again with the same arguments",
            "retryable": true,
            "tool_name": tool_name,
        }));
        if let Some(accepted) = accepted {
            if let Err(error) = self.settle_denied_row(accepted, &payload).await {
                tracing::warn!(%error, tool_name, "a refused tool call's row could not be settled");
            }
        }
        self.skip_tool_result(tool_name, payload)
    }

    async fn settle_denied_row(
        &self,
        accepted: &AcceptedToolCall,
        payload: &str,
    ) -> anyhow::Result<()> {
        let mut row = ToolCallLifecycle::load_by_doc_id_as(
            self.node.clone(),
            accepted.actor.clone(),
            &accepted.tool_call_doc_id,
            &self.node_did,
            &accepted.session_id,
            self.active_requester_did().await.as_deref(),
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("refused tool call has no stored row"))?;
        row.bind_agent_signer(accepted.agent_signer.clone())?;
        match row.state() {
            ToolCallState::Pending => {
                row.spawn_failed(FailureClass::ServiceUnavailable, payload)
                    .await
            }
            ToolCallState::Running => row
                .fail_raw_with_presentation(
                    payload,
                    payload,
                    FailureClass::ServiceUnavailable,
                    gents_protocol::output::PayloadPresentation::Full,
                )
                .await
                .map(|_| ()),
            _ => Ok(()),
        }
    }
}
