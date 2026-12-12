//! The Goal tools as the tool-call hook dispatches them: the hook owns the
//! call's lifecycle (turn sequence, dispatch adoption, running, terminal
//! write) and the Goals plugin answers the call. The composition root hands
//! the plugin's answerer to the hook.

use super::after_effect;
use gents_inference::llm::ToolCallHookAction;
use gents_protocol::goal_names::GOAL_TOOL_NAME;
use gents_session::goal_tools::{GoalToolCall, GoalToolReply};

use crate::call::hook::DefraSessionHook;

impl DefraSessionHook {
    pub(super) async fn persist_goal_tool_call(
        &self,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
    ) -> anyhow::Result<ToolCallHookAction> {
        let (session_id, request_id, deadline_at, _sequence) =
            self.ensure_assistant_turn_sequence().await?;
        let mut lifecycle = self
            .adopt_accepted_tool_dispatch(
                &crate::call::hook::ToolDispatch {
                    internal_call_id,
                    provider_call_id: tool_call_id.as_deref(),
                    request_id: &request_id,
                    session_id: &session_id,
                    tool_name: GOAL_TOOL_NAME,
                    args,
                    deadline_at,
                },
                gents_protocol::tool_call::AwaitMode::Foreground,
            )
            .await?;
        lifecycle.start_running().await?;
        let reply = self
            .goal_tools
            .answer(&GoalToolCall {
                node: &self.node,
                node_did: &self.node_did,
                session_id: &session_id,
                request_id: &request_id,
                args,
                can_create: self.tool_bindings().goal_creation_enabled,
                request_doc_id: lifecycle.request_doc_id(),
                actor: lifecycle.actor(),
                agent_signer: lifecycle.agent_signer(),
                output_obligation_gate: self.output_obligation_gate.as_deref(),
            })
            .await?;
        after_effect(match reply {
            GoalToolReply::Complete(result) => {
                self.complete_control_tool_call(&mut lifecycle, GOAL_TOOL_NAME, result)
                    .await
            }
            GoalToolReply::Fail(result, failure) => {
                self.fail_control_tool_call(&mut lifecycle, GOAL_TOOL_NAME, result, failure)
                    .await
            }
        })
    }
}
