#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InterruptDisposition {
    Cancel,
    Retain,
}

impl InterruptDisposition {
    pub fn of(state: ToolCallState, await_mode: AwaitMode) -> Self {
        match (state, await_mode) {
            (ToolCallState::Pending, _) => Self::Cancel,
            (ToolCallState::Running, AwaitMode::Foreground) => Self::Cancel,
            _ => Self::Retain,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Retain => "retain",
        }
    }
}

use completion_delivery::CompletionDelivery;
use gents_protocol::tool_call::{AwaitMode, CancelCause, ToolCallState};
use gents_session::session::plugin_effect_rows::PluginEffectBinding;
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;

pub mod completion_delivery;
pub mod delivery;
pub(crate) use delivery::publish_background_receipt_in_txn;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod file_inventory;
#[cfg(not(any(test, feature = "test-fixtures")))]
pub(crate) mod file_inventory;
pub mod query;
pub use gents_session::tool_call::query::result::{
    load_tool_call_arguments, load_tool_call_file_changes, load_tool_call_presentation,
    load_tool_call_result, load_tool_file_change_observation, render_tool_result,
    ToolFileChangeRead,
};
pub(crate) mod plugin_receipt;
pub use plugin_receipt::ReceiptDecision;
#[cfg(any(test, feature = "test-fixtures"))]
#[doc(hidden)]
pub mod admission_fixture;
mod recovery;
mod session_message_call;
mod transition;

use gents_loop::tool_call_lifecycle::FailureClass;

#[cfg(test)]
mod background_conformance;
#[cfg(test)]
mod client_control_race_tests;
#[cfg(test)]
mod composed_conformance;
#[cfg(test)]
mod file_contents_store_tests;
#[cfg(test)]
mod pushdown_tests;
#[cfg(test)]
mod recovery_atomicity_tests;
#[cfg(test)]
mod recovery_closeout_conformance;
#[cfg(test)]
mod recovery_conformance;
#[cfg(test)]
mod recovery_orphan_conformance;
#[cfg(test)]
mod request_scope_conformance;
#[cfg(test)]
mod session_activity_conformance;

mod plugin_effect;
pub(crate) use gents_session::request::streaming::AcceptedToolCall;
pub(crate) use recovery::RunningToolCallSnapshot;
pub use recovery::{
    deadline_at_is_expired, deadline_is_expired, BackgroundCompletionSideEffectReport,
    OrphanedBackgroundToolReport, TerminalParentToolReport, ToolCallRecoveryReport,
};
pub use transition::CausedRequestTerminal;
pub use transition::IllegalToolCallTransition;
pub(crate) use transition::PluginJobTerminal;

/// Which owner terminates a tool-call row. A [`Self::SessionMessage`] row
/// (Lean `ToolOperation.sessionMessage`) has no host process: its terminal
/// is the terminal output of the request it caused. A [`Self::PluginJob`] row
/// (Lean `ToolOperation.pluginJob`) is the row whose `job_pin` is present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRowKind {
    Native,
    /// An `agent_new`/`agent_message` row. It has no deadline (Lean
    /// `session_message_row_left_running`): the stored `deadline_at` is the
    /// accepted dispatch deadline, never a terminal cause, so the caused
    /// request's result always reaches the calling session.
    SessionMessage,
    /// A plugin job: a background row pinned by `job_pin`. The restart sweep
    /// leaves it running and it never returns to the foreground.
    PluginJob,
}

impl ToolRowKind {
    /// The kind of a stored row: pluginJob when `job_pin` is present,
    /// sessionMessage when `agent` runs in background mode (`agent new` /
    /// `agent message`), otherwise native.
    pub(crate) fn of_row(tool_name: &str, await_mode: AwaitMode, has_job_pin: bool) -> Self {
        if has_job_pin {
            Self::PluginJob
        } else if gents_protocol::tool_names::is_session_message_row(tool_name, await_mode.as_str())
        {
            Self::SessionMessage
        } else {
            Self::Native
        }
    }

    /// Whether the orphan sweep may settle a row of this kind and await mode.
    pub fn in_orphan_sweep_scope(self, await_mode: AwaitMode) -> bool {
        await_mode == AwaitMode::Background && self == Self::Native
    }

    /// Whether a running background row of this kind may flip to foreground.
    pub fn may_foreground(self) -> bool {
        !matches!(self, Self::SessionMessage | Self::PluginJob)
    }
}

#[derive(Clone)]
pub struct ToolCallLifecycle {
    pub actor: identity::Did,
    agent_signer: Option<gents_store::identity::ManagedAgentSigner>,
    node: Arc<EmbeddedNode>,
    request_id: String,
    request_doc_id: Option<String>,
    pub session_id: String,
    /// Immutable scope key used by filtered replication.
    node_did: String,
    requester_did: Option<String>,
    tool_call_id: String,
    /// Immutable accepted-header provenance used to pair the native result.
    call_id: Option<String>,
    pub message_sequence: u32,
    tool_name: String,
    kind: ToolRowKind,
    /// Exact accepted assistant header that introduced this physical call.
    accepted_header_doc_id: Option<String>,
    pub arguments: Option<gents_protocol::output::PayloadRef>,
    execution_generation: Option<String>,
    plugin_receipt: Option<gents_protocol::plugin::PluginExecutionReceipt>,
    /// Data writes a plugin tool returned beside its output; committed with a
    /// Completed terminal and discarded by any other.
    plugin_writes: Option<gents_plugin_exec::tool::PluginToolWrites>,
    /// Model-facing refusal text persisted when deferred plugin writes failed
    /// and rolled back a `Completed` terminal into `Failed`.
    plugin_writes_refusal: Option<String>,
    file_capture: Option<file_inventory::FileCapture>,
    /// Immutable physical provenance for dispatch, recovery, and completion routing.
    spawned_by_tool_call_doc_id: Option<String>,
    plugin_effect: Option<PluginEffectBinding>,
    doc_id: Option<String>,
    pub deadline_at: chrono::DateTime<chrono::Utc>,
    state: ToolCallState,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
    completed_at: Option<chrono::DateTime<chrono::Utc>>,
    failure_class: Option<FailureClass>,
    cancel_cause: Option<CancelCause>,
    selected_tool_identity: Option<SelectedToolIdentity>,
    pub(crate) await_mode: AwaitMode,
    /// The Agent's resolved Tools `host.max_background_tool_calls`, checked
    /// when this call reserves a background slot on its parent request. The
    /// hook binds it at dispatch; a lifecycle read back from its row uses the
    /// host ceiling.
    background_limit: gents_protocol::job::BackgroundLimit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectedToolIdentity {
    service_id: String,
    tool_name: String,
}

#[derive(Clone, Debug)]
pub struct SpawnedBackgroundToolAdmission {
    pub tool_name: String,
    pub deadline_at: chrono::DateTime<chrono::Utc>,
    /// Remote target identity recorded at creation for later wait-policy lookup.
    pub selected_tool_identity: Option<(String, String)>,
}

impl ToolCallLifecycle {
    pub fn access(&self) -> anyhow::Result<gents_store::config_client::ConfigAccess> {
        Ok(
            gents_store::config_client::ConfigAccess::local_with_optional_agent_signer(
                self.node.clone(),
                self.actor.clone(),
                self.agent_signer.clone(),
            )?,
        )
    }

    pub fn inherit_signer(&mut self, source: &Self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.actor == source.actor && self.node_did == source.node_did,
            "reloaded tool actor differs from its original binding"
        );
        self.agent_signer = source.agent_signer.clone();
        Ok(())
    }

    pub fn bind_agent_signer(
        &mut self,
        signer: Option<gents_store::identity::ManagedAgentSigner>,
    ) -> anyhow::Result<()> {
        if let Some(signer) = &signer {
            gents_store::config_client::ConfigAccess::local_with_agent_signer(
                self.node.clone(),
                self.actor.clone(),
                signer.clone(),
            )?;
        }
        self.agent_signer = signer;
        Ok(())
    }
    /// Adopt a pending row atomically published with an accepted provider header.
    pub fn from_accepted(
        node: Arc<EmbeddedNode>,
        node_did: String,
        requester_did: Option<String>,
        accepted: AcceptedToolCall,
        deadline_at: chrono::DateTime<chrono::Utc>,
        await_mode: AwaitMode,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            accepted.await_mode == AwaitMode::Foreground || await_mode == AwaitMode::Background,
            "dispatch await mode conflicts with the accepted background publication"
        );
        Ok(Self {
            actor: accepted.actor.clone(),
            agent_signer: accepted.agent_signer.clone(),
            node,
            request_id: String::new(),
            request_doc_id: Some(accepted.request_doc_id),
            session_id: accepted.session_id,
            node_did,
            requester_did: requester_did.and_then(|did| {
                let did = did.trim();
                (!did.is_empty()).then(|| did.to_owned())
            }),
            tool_call_id: accepted.id,
            call_id: accepted.call_id,
            message_sequence: accepted.message_sequence,
            kind: ToolRowKind::of_row(&accepted.tool_name, accepted.await_mode, false),
            tool_name: accepted.tool_name,
            accepted_header_doc_id: Some(accepted.accepted_header_doc_id),
            arguments: Some(accepted.arguments),
            execution_generation: Some(accepted.execution_generation),
            plugin_receipt: None,
            plugin_writes: None,
            plugin_writes_refusal: None,
            file_capture: None,
            spawned_by_tool_call_doc_id: None,
            plugin_effect: None,
            doc_id: Some(accepted.tool_call_doc_id),
            deadline_at,
            state: ToolCallState::Pending,
            started_at: None,
            completed_at: None,
            failure_class: None,
            cancel_cause: None,
            selected_tool_identity: None,
            await_mode,
            background_limit: Default::default(),
        })
    }

    pub(crate) fn stage_plugin_receipt(
        &mut self,
        receipt: Option<gents_protocol::plugin::PluginExecutionReceipt>,
    ) {
        if receipt.is_some() {
            self.plugin_receipt = receipt;
        }
    }

    pub fn stage_deferred_writes(
        &mut self,
        writes: Option<gents_loop::live_output::DeferredToolWrites>,
    ) {
        if let Some(writes) = writes.as_ref() {
            if let Some(pending) =
                writes.downcast_ref::<gents_plugin_exec::tool::PluginToolWrites>()
            {
                self.plugin_writes = Some(pending.clone());
            }
            if let Some(changes) =
                writes.downcast_ref::<gents_session::file_contents::FileChanges>()
            {
                self.file_capture = Some(file_inventory::FileCapture::Images(changes.clone()));
            }
            if writes
                .downcast_ref::<gents_session::file_contents::VerifiedUnchanged>()
                .is_some()
            {
                self.file_capture = Some(file_inventory::FileCapture::Unchanged {
                    tool_call_doc_id: self.doc_id.clone(),
                });
            }
        }
    }

    pub(crate) fn take_plugin_writes_refusal(&mut self) -> Option<String> {
        self.plugin_writes_refusal.take()
    }

    pub fn doc_id(&self) -> Option<&str> {
        self.doc_id.as_deref()
    }

    pub fn with_requester_did(mut self, requester_did: Option<String>) -> Self {
        self.requester_did = requester_did.and_then(|did| {
            let did = did.trim();
            (!did.is_empty()).then(|| did.to_string())
        });
        self
    }

    pub fn with_request_doc_id(mut self, request_doc_id: Option<String>) -> Self {
        self.request_doc_id = request_doc_id.filter(|doc_id| !doc_id.trim().is_empty());
        self
    }

    pub(crate) fn with_background_limit(
        mut self,
        limit: gents_protocol::job::BackgroundLimit,
    ) -> Self {
        self.background_limit = limit;
        self
    }

    pub(crate) fn background_limit(&self) -> gents_protocol::job::BackgroundLimit {
        self.background_limit
    }

    pub(crate) fn with_selected_tool_identity(
        mut self,
        selected: Option<(String, String)>,
    ) -> Self {
        if let Some((service_id, tool_name)) = selected {
            self.selected_tool_identity = Some(SelectedToolIdentity {
                service_id,
                tool_name,
            });
        }
        self
    }

    /// Deadline expiry is inclusive; fresh output admission uses `now > deadline`.
    pub(crate) fn is_deadline_expired(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.deadline_at <= now
    }

    /// The owner that terminates this row; see [`ToolRowKind`].
    pub(crate) fn kind(&self) -> ToolRowKind {
        self.kind
    }

    pub(crate) fn interrupt_disposition(&self) -> InterruptDisposition {
        InterruptDisposition::of(self.state, self.await_mode)
    }

    pub(crate) fn is_background_tool_bridge(&self) -> bool {
        self.await_mode == AwaitMode::Background
            && self.spawned_by_tool_call_doc_id.is_none()
            && self.plugin_effect.is_none()
    }

    pub(crate) fn is_plugin_effect(&self) -> bool {
        self.plugin_effect.is_some()
    }

    pub(crate) fn is_spawned_background(&self) -> bool {
        self.spawned_by_tool_call_doc_id.is_some()
    }

    pub(crate) fn terminal_persistence_status(&self, completion_reason: Option<&str>) -> String {
        if (self.is_background_tool_bridge() || self.is_spawned_background())
            && self.state != ToolCallState::Pending
        {
            CompletionDelivery::Pending {
                reason: completion_reason,
            }
        } else {
            CompletionDelivery::Delivered
        }
        .render()
    }

    pub fn actor(&self) -> &identity::Did {
        &self.actor
    }

    pub(crate) fn agent_signer(&self) -> Option<gents_store::identity::ManagedAgentSigner> {
        self.agent_signer.clone()
    }

    pub(crate) fn node(&self) -> &std::sync::Arc<defra_node::Node> {
        &self.node
    }

    pub(crate) fn await_mode(&self) -> AwaitMode {
        self.await_mode
    }

    pub(crate) fn started_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.started_at
    }

    pub(crate) fn completed_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.completed_at
    }

    pub fn state(&self) -> ToolCallState {
        self.state
    }

    pub fn request_doc_id(&self) -> Option<&str> {
        self.request_doc_id.as_deref()
    }

    pub(crate) fn request_id(&self) -> &str {
        &self.request_id
    }

    pub async fn calling_request_id(&self) -> anyhow::Result<String> {
        if !self.request_id.trim().is_empty() {
            return Ok(self.request_id.clone());
        }
        let doc_id = self
            .request_doc_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("tool invocation lacks its calling request document"))?;
        let request = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
            &self.access()?,
            doc_id,
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("tool invocation's calling request disappeared"))?;
        anyhow::ensure!(
            request.node_did == self.node_did
                && request.session_id == self.session_id
                && request.requester_did == self.requester_did
                && !request.request_id.trim().is_empty(),
            "tool invocation's calling request scope is inconsistent"
        );
        Ok(request.request_id)
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn node_did(&self) -> &str {
        &self.node_did
    }

    pub fn requester_did(&self) -> Option<&str> {
        self.requester_did.as_deref()
    }

    pub(crate) fn tool_name(&self) -> &str {
        &self.tool_name
    }

    pub(crate) async fn output_budget(&self) -> usize {
        let agent_did = match &self.request_doc_id {
            Some(doc_id) => {
                let request = match self.access() {
                    Ok(access) => {
                        gents_session::request::binding::load_agent_request_by_doc_id_with_access(
                            &access, doc_id,
                        )
                        .await
                    }
                    Err(error) => Err(error),
                };
                match request {
                    Ok(request) => request.map(|request| request.agent_did),
                    Err(error) => {
                        tracing::warn!(
                            request_doc_id = %doc_id,
                            tool_call_id = %self.tool_call_id,
                            error = %format!("{error:#}"),
                            "output budget uses the default: owning request did not load"
                        );
                        None
                    }
                }
            }
            None => None,
        };
        match agent_did {
            Some(agent_did) => {
                gents_tools::surface::configured_output_budget(
                    &self.node,
                    &self.node_did,
                    &agent_did,
                    &self.tool_name,
                )
                .await
            }
            None => gents_tools::native::DEFAULT_MAX_COMMAND_CHARS,
        }
    }

    pub(crate) fn selected_service_id(&self) -> Option<&str> {
        self.selected_tool_identity
            .as_ref()
            .map(|selected| selected.service_id.as_str())
    }

    pub fn tool_call_id(&self) -> &str {
        &self.tool_call_id
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn execution_generation(&self) -> Option<&str> {
        self.execution_generation.as_deref()
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn accepted_header_doc_id(&self) -> Option<&str> {
        self.accepted_header_doc_id.as_deref()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.state == ToolCallState::Running
    }

    pub(crate) fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.state == ToolCallState::Cancelled
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn set_state(&mut self, state: ToolCallState) {
        self.state = state;
    }

    #[cfg(test)]
    pub(crate) fn set_started_at(&mut self, t: Option<chrono::DateTime<chrono::Utc>>) {
        self.started_at = t;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_row_kind_is_session_message_for_background_agent_rows() {
        assert_eq!(
            ToolRowKind::of_row(
                gents_protocol::tool_names::AGENT_TOOL_NAME,
                AwaitMode::Background,
                false
            ),
            ToolRowKind::SessionMessage
        );
        assert_eq!(
            ToolRowKind::of_row(
                gents_protocol::tool_names::AGENT_TOOL_NAME,
                AwaitMode::Foreground,
                false
            ),
            ToolRowKind::Native
        );
        assert_eq!(
            ToolRowKind::of_row("tool", AwaitMode::Background, false),
            ToolRowKind::Native
        );
        assert_eq!(
            ToolRowKind::of_row("tool", AwaitMode::Background, true),
            ToolRowKind::PluginJob
        );
    }
}
#[cfg(test)]
mod pushdown_tests_toolcalls_19;
#[cfg(test)]
mod pushdown_tests_toolcalls_24;
