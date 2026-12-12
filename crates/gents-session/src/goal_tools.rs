//! The Goal tools trait seam between the tool-call hook (`gents-toolcalls`)
//! and the Goals plugin (`gents-automation`).

use std::sync::Arc;

use anyhow::anyhow;
use async_trait::async_trait;
use defra_node::Node as EmbeddedNode;
use gents_loop::output_obligation::OutputObligationCheck;
use gents_loop::tool_call_lifecycle::FailureClass;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::ManagedAgentSigner;

/// One running Goal tool call, as the Goals plugin answers it.
pub struct GoalToolCall<'a> {
    pub node: &'a Arc<EmbeddedNode>,
    pub node_did: &'a str,
    pub session_id: &'a str,
    pub request_id: &'a str,
    pub args: &'a str,
    pub can_create: bool,
    pub request_doc_id: Option<&'a str>,
    pub actor: &'a identity::Did,
    pub agent_signer: Option<ManagedAgentSigner>,
    pub output_obligation_gate: Option<&'a dyn OutputObligationCheck>,
}

impl<'a> GoalToolCall<'a> {
    pub fn node(&self) -> &'a Arc<EmbeddedNode> {
        self.node
    }

    pub fn node_did(&self) -> &'a str {
        self.node_did
    }

    pub fn session_id(&self) -> &'a str {
        self.session_id
    }

    pub fn request_id(&self) -> &'a str {
        self.request_id
    }

    pub fn args(&self) -> &'a str {
        self.args
    }

    pub fn can_create(&self) -> bool {
        self.can_create
    }

    pub fn request_doc_id(&self) -> Option<&'a str> {
        self.request_doc_id
    }

    /// The call's actor reading through ACP, without its signer.
    pub fn actor_access(&self) -> ConfigAccess {
        ConfigAccess::local_as(self.node.clone(), self.actor.clone())
    }

    /// The call's actor with its signer, for writes.
    pub fn access(&self) -> anyhow::Result<ConfigAccess> {
        Ok(ConfigAccess::local_with_optional_agent_signer(
            self.node.clone(),
            self.actor.clone(),
            self.agent_signer.clone(),
        )?)
    }

    pub fn output_obligation_gate(&self) -> Option<&'a dyn OutputObligationCheck> {
        self.output_obligation_gate
    }
}

/// The result a Goal tool call terminates with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalToolReply {
    Complete(String),
    Fail(String, FailureClass),
}

#[async_trait]
pub trait GoalTools: Send + Sync {
    async fn answer(&self, call: &GoalToolCall<'_>) -> anyhow::Result<GoalToolReply>;
}

/// The Goal tools of a hook that has no Goals plugin attached: every call
/// fails.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoGoalTools;

#[async_trait]
impl GoalTools for NoGoalTools {
    async fn answer(&self, _call: &GoalToolCall<'_>) -> anyhow::Result<GoalToolReply> {
        Err(anyhow!("no Goals plugin is attached"))
    }
}

pub fn json_string(value: serde_json::Value) -> String {
    crate::session::output_render::render(
        &value,
        &[
            "output",
            "result",
            "processes",
            "entries",
            "sessions",
            "agents",
            "message",
            "status",
            "process",
            "error",
            "next_call",
            "next_offset",
            "ok",
        ],
    )
    .expect("JSON values serialize")
}
