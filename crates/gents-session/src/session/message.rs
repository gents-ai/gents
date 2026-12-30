use anyhow::Result;
#[cfg(test)]
use gents_documents::AgentToolConfig;
use serde::Deserialize;

#[cfg(test)]
mod agent_tools_tests;
#[cfg(test)]
mod delivery_conformance;

mod body;
#[cfg(feature = "embedded-node")]
pub mod command;
pub mod commit;
#[cfg(feature = "embedded-node")]
mod discovery;
mod goals;
#[cfg(feature = "embedded-node")]
pub mod inspection;
#[cfg(feature = "embedded-node")]
mod interrupt;
pub mod plan;
#[cfg(feature = "embedded-node")]
pub mod target;

pub const AGENT_TARGET_WIRING_HINT: &str =
    "To reach another agent, create an agent-target and add it to Tools.agents.target_ids (or ask an operator).";

pub fn disallowed_agent_target_message(agent: &str) -> String {
    format!("'{agent}' is not an allowed agent for this agent. {AGENT_TARGET_WIRING_HINT}")
}

#[cfg(feature = "embedded-node")]
pub use body::render_body;
pub use body::{load_configured_task, render_task_body};
#[cfg(feature = "embedded-node")]
pub use command::{
    agent_advertised_verbs, parse_agent_command_str, parse_agent_command_str_for, AgentCommand,
    AgentCommandError, AgentToolParams,
};
#[cfg(feature = "embedded-node")]
pub use commit::{commit, load_receipt, SessionMessageCall};
pub use commit::{
    stage_planned_write_in_txn, CommitError, SessionMessageReceipt, ToolCallTerminal,
};
#[cfg(feature = "embedded-node")]
pub use discovery::{agent_session_list, is_starter, AgentSessionListArgs};
pub use goals::{NoSessionMessageGoals, RequestGoalAssignment, SessionGoal, SessionMessageGoals};
#[cfg(feature = "embedded-node")]
pub use inspection::{
    agent_session_read, read_session, AgentSessionReadArgs, ReadSession, REQUEST_AMBIGUOUS,
    REQUEST_NOT_READABLE,
};
#[cfg(feature = "embedded-node")]
pub use interrupt::{
    agent_interrupt_allowed, interrupt_refusal, interrupt_session, interrupt_session_with_access,
};
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub use plan::plan;
#[cfg(feature = "embedded-node")]
pub use plan::plan_with_delivery;
pub use plan::{MessageContent, Plan, PlanRefusal};
#[cfg(feature = "embedded-node")]
pub use target::{
    agent_list, load_caller_session_tools, resolve_send_target, target_agent_exists, target_scope,
};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBody {
    pub task_id: String,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentNewArgs {
    pub agent: String,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub task: Option<TaskBody>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentMessageArgs {
    pub session_id: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub task: Option<TaskBody>,
    #[serde(default)]
    pub delivery: Option<AgentMessageDelivery>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageDelivery {
    Queue,
    Steer,
    Interrupt,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentInterruptArgs {
    pub session_id: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentListArgs {}

pub enum MessageBody<'a> {
    Prompt(&'a str),
    Task(&'a TaskBody),
}

pub fn message_body<'a>(
    field: &str,
    prompt: Option<&'a String>,
    task: Option<&'a TaskBody>,
) -> Result<MessageBody<'a>, String> {
    match (prompt.map(|prompt| prompt.trim()), task) {
        (Some(prompt), None) if !prompt.is_empty() => Ok(MessageBody::Prompt(prompt)),
        (None, Some(task)) if !task.task_id.trim().is_empty() => Ok(MessageBody::Task(task)),
        (Some(_), None) => Err(format!("{field} must be non-empty")),
        (None, Some(_)) => Err("task.task_id must be non-empty".to_owned()),
        _ => Err(format!("provide exactly one of {field} or task")),
    }
}

impl AgentNewArgs {
    pub fn body(&self) -> Result<MessageBody<'_>, String> {
        message_body("prompt", self.prompt.as_ref(), self.task.as_ref())
    }
}

impl AgentMessageArgs {
    pub fn body(&self) -> Result<MessageBody<'_>, String> {
        message_body("message", self.message.as_ref(), self.task.as_ref())
    }

    pub fn delivery(&self) -> AgentMessageDelivery {
        self.delivery.unwrap_or(AgentMessageDelivery::Queue)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Request,
    Queued,
    Steering,
}

impl Delivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Queued => "queue",
            Self::Steering => "steer",
        }
    }
}

pub struct RenderedBody {
    pub content: String,
    /// The rendered objective, token budget and limits of a Task's Goal.
    pub goal: Option<(String, Option<i64>, gents_protocol::goal::GoalLimits)>,
}
