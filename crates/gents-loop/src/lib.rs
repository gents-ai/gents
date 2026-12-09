//! Vocabulary layer: the `wasm32-wasip1`-compatible provider turn loop and provider-input shaping.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Shared/`; test fixtures live in `src/test_support/` (`test-fixtures`).

pub mod account_usage;
pub mod backend_provider;
pub mod claude_messages_body;
pub mod claude_platform;
pub mod compaction;
pub mod completion_retry;
pub mod error;
pub mod execution_origin;
pub mod execution_policy;
pub mod google_interactions_wire;
pub mod live_output;
pub mod loop_stream;
pub mod openai_chat_wire;
pub mod openai_responses_wire;
pub mod openai_wire;
pub mod openrouter_wire;
pub mod output_obligation;
pub mod prompt;
pub mod provider;
pub mod provider_activity;
pub mod provider_audit;
pub mod provider_call;
pub mod provider_input;
pub mod provider_limit;
pub mod provider_patches;
pub mod provider_stream;
pub mod provider_usage;
pub mod receipt_ids;
pub mod rendered_request;
pub mod request_end_reason;
pub mod request_files;
pub mod request_lifecycle;
mod rt;
pub mod session_hook;
pub mod stream_processor;
pub mod stream_writer;
pub mod tool;
pub mod tool_call_lifecycle;
pub mod tool_effects;
pub mod tool_policy;
pub mod truncation;

pub use session_hook::SessionHook;

pub use gents_protocol::message;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    Required,
    Specific(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookAction {
    Continue,
    Terminate { reason: String },
}

impl HookAction {
    pub fn cont() -> Self {
        Self::Continue
    }

    pub fn terminate(reason: impl Into<String>) -> Self {
        Self::Terminate {
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolResultHookAction {
    Continue,
    ReplaceOutcome(Box<crate::tool_call_lifecycle::ToolOutcome>),
    Terminate { reason: String },
}

impl ToolResultHookAction {
    pub fn cont() -> Self {
        Self::Continue
    }

    pub fn replace_outcome(outcome: crate::tool_call_lifecycle::ToolOutcome) -> Self {
        Self::ReplaceOutcome(Box::new(outcome))
    }

    pub fn terminate(reason: impl Into<String>) -> Self {
        Self::Terminate {
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallHookAction {
    Continue,
    Skip { reason: String },
    Terminate { reason: String },
}

impl ToolCallHookAction {
    pub fn cont() -> Self {
        Self::Continue
    }

    pub fn skip(reason: impl Into<String>) -> Self {
        Self::Skip {
            reason: reason.into(),
        }
    }

    pub fn terminate(reason: impl Into<String>) -> Self {
        Self::Terminate {
            reason: reason.into(),
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;

#[cfg(test)]
mod end_to_end_test;

#[cfg(test)]
#[path = "prompt_assembly_conformance_tests.rs"]
mod prompt_assembly_conformance;
