use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;

use super::delivery::{BackgroundReceiptBinding, DispatchStart};
use super::ToolCallLifecycle;
use gents_protocol::tool_call::ToolCallState;
use gents_session::session::message::{SessionMessageCall, ToolCallTerminal};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};

impl SessionMessageCall for ToolCallLifecycle {
    type ReceiptBinding = BackgroundReceiptBinding;
    type DispatchStart = DispatchStart;
    type Admission = crate::call::hook::persistence::AdmissionGuard;

    fn doc_id(&self) -> Option<&str> {
        ToolCallLifecycle::doc_id(self)
    }

    fn actor(&self) -> &identity::Did {
        ToolCallLifecycle::actor(self)
    }

    fn node_did(&self) -> &str {
        ToolCallLifecycle::node_did(self)
    }

    fn session_id(&self) -> &str {
        ToolCallLifecycle::session_id(self)
    }

    fn requester_did(&self) -> Option<&str> {
        ToolCallLifecycle::requester_did(self)
    }

    fn request_doc_id(&self) -> Option<&str> {
        ToolCallLifecycle::request_doc_id(self)
    }

    fn tool_call_id(&self) -> &str {
        ToolCallLifecycle::tool_call_id(self)
    }

    fn is_pending(&self) -> bool {
        self.state() == ToolCallState::Pending
    }

    fn is_running(&self) -> bool {
        self.state() == ToolCallState::Running
    }

    fn has_started(&self) -> bool {
        self.started_at().is_some()
    }

    fn unsuccessful_terminal(&self) -> Option<ToolCallTerminal> {
        match self.state() {
            ToolCallState::Failed => Some(ToolCallTerminal::Failed),
            ToolCallState::TimedOut => Some(ToolCallTerminal::TimedOut),
            ToolCallState::Cancelled => Some(ToolCallTerminal::Cancelled),
            ToolCallState::Pending | ToolCallState::Running | ToolCallState::Completed => None,
        }
    }

    fn access(&self) -> Result<ConfigAccess> {
        ToolCallLifecycle::access(self)
    }

    fn background_receipt_binding(&self) -> Result<BackgroundReceiptBinding> {
        ToolCallLifecycle::background_receipt_binding(self)
    }

    fn dispatch_start(&self) -> Result<DispatchStart> {
        ToolCallLifecycle::dispatch_start(self)
    }

    fn mark_started(&mut self, started_at: DateTime<Utc>) {
        ToolCallLifecycle::mark_started(self, started_at)
    }

    async fn reload(&self, node: &Arc<EmbeddedNode>, doc_id: &str) -> Result<Option<Self>> {
        let Some(mut durable) = ToolCallLifecycle::load_by_doc_id_as(
            node.clone(),
            ToolCallLifecycle::actor(self).clone(),
            doc_id,
            ToolCallLifecycle::node_did(self),
            ToolCallLifecycle::session_id(self),
            ToolCallLifecycle::requester_did(self),
        )
        .await?
        else {
            return Ok(None);
        };
        durable.inherit_signer(self)?;
        Ok(Some(durable.with_background_limit(self.background_limit())))
    }

    async fn admission(&self) -> Result<Self::Admission> {
        ToolCallLifecycle::admission_gate(self).await
    }

    async fn start_running_in_txn(
        txn: &ConfigApplyTxn<'_>,
        start: &DispatchStart,
        admission: &Self::Admission,
    ) -> Result<Option<DateTime<Utc>>> {
        Ok(
            match super::delivery::start_running_in_txn(txn, start, None, Some(admission)).await? {
                super::delivery::DispatchStartOutcome::Started(started_at) => Some(started_at),
                super::delivery::DispatchStartOutcome::Reused(_)
                | super::delivery::DispatchStartOutcome::Rejected => None,
            },
        )
    }

    async fn publish_background_receipt_in_txn(
        txn: &ConfigApplyTxn<'_>,
        binding: &BackgroundReceiptBinding,
        receipt: &str,
    ) -> Result<Vec<gents_store::config_client::session_children::SessionChildTarget>> {
        let (_, children) =
            super::delivery::publish_background_receipt_in_txn(txn, binding, receipt).await?;
        Ok(children)
    }

    async fn load_result_text(
        access: &ConfigAccess,
        tool_call_doc_id: &str,
        node_did: &str,
        session_id: &str,
        requester_did: Option<&str>,
    ) -> Result<Option<String>> {
        let read = gents_session::tool_call::query::result::load_tool_call_read(
            access,
            tool_call_doc_id,
            node_did,
            session_id,
            requester_did,
        )
        .await?;
        let Some(message) = read.result else {
            return Ok(None);
        };
        Ok(Some(
            gents_session::tool_call::query::result::render_tool_result(&message)?,
        ))
    }
}
