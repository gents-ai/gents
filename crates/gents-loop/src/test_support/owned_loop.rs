//! What a test driving the owned loop hands it: a configuration, tools and a
//! hook recording what the loop asked of it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use gents_protocol::message::Message;
use nuclei::sync::Notify;
use serde_json::json;

use crate::backend_provider::BackendProviderKind;
use crate::loop_stream::LoopConfig;
use crate::openai_wire::OpenAiWireApi;
use crate::provider_input::ProviderInputCounter;
use crate::session_hook::SessionHook;
use crate::tool::{Tool, ToolCallEnvelope, ToolDefinition, ToolError};
use crate::tool_call_lifecycle::{FailureClass, ToolOutcome};
use crate::{HookAction, ToolCallHookAction, ToolResultHookAction};

pub fn test_loop_config() -> LoopConfig {
    LoopConfig {
        provider_call: Default::default(),
        replay: crate::loop_stream::LoopReplayInput::default(),
        provider_input_counter: Arc::new(ProviderInputCounter::new(
            BackendProviderKind::OpenAiCompatible,
            OpenAiWireApi::ChatCompletions,
            "test-model",
        )),
        preamble: Some("You are a helpful assistant.".to_string()),
        context_message: None,
        temperature: None,
        max_tokens: None,
        aggregate_token_budget: None,
        additional_params: None,
        structured_output: None,
        tool_choice: None,
        configuration_guard: None,
        turn_selection_refresh: None,
        tool_rebinding: None,
        on_rendered_request: None,
        turn_compactor: None,
        active_reduction_keys: Vec::new(),
        reduction_chain_keys: Vec::new(),
        initial_turn_index: 0,
        resume_from_history: false,
        context_window: 128_000,
        compaction_threshold: 0.75,
        context_calibration: Default::default(),
        retry_policy: crate::completion_retry::CompletionRetryPolicy::interactive_default(),
        provider_idle_timeout: None,
        deadline: None,
        max_turns: 8,
        summary_at_limit: false,
        no_progress_stop: false,
        write_within: None,
        max_invalid_tool_calls: crate::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS,
        repeated_tool_failure_limit: crate::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT,
        output_obligation_gate: None,
        folded_prompts: Vec::new(),
        authored_input: None,
        tool_context: crate::tool::ToolCallEnvelope::default(),
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResponsesArgs {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<ResponsesMode>,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub enum ResponsesMode {
    Normal,
}

pub struct ResponsesTool(pub Arc<Mutex<Vec<String>>>);

impl Tool for ResponsesTool {
    const NAME: &'static str = "echo";
    type Error = ToolError;
    type Args = ResponsesArgs;
    type Output = String;

    async fn definition(&self, _: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.into(),
            description: String::new(),
            parameters: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": {"type": "string"},
                    "mode": {"type": "string", "enum": ["Normal"]}
                },
                "additionalProperties": false
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &ToolCallEnvelope,
    ) -> Result<String, Self::Error> {
        self.0
            .lock()
            .unwrap()
            .push(serde_json::to_string(&args).unwrap());
        Ok(args.text.to_uppercase())
    }
}

pub struct EchoTool {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub policy_allows: bool,
}

#[derive(serde::Deserialize)]
pub struct EchoArgs {
    pub text: String,
}

impl Tool for EchoTool {
    const NAME: &'static str = "echo";
    type Error = ToolError;
    type Args = EchoArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Echoes its input, uppercased.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
            }),
        }
    }

    fn admit(&self, _args: &Self::Args, _context: &ToolCallEnvelope) -> Result<(), Self::Error> {
        if self.policy_allows {
            Ok(())
        } else {
            Err(ToolError::ReportedFailure {
                class: FailureClass::PolicyDenied,
                text: "echo denied by tool policy".into(),
            })
        }
    }

    fn into_dyn_error(error: Self::Error) -> ToolError {
        error
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        self.calls
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(args.text.clone());
        Ok(args.text.to_uppercase())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedCall {
    CompletionCall { prompt: String },
    ToolCall { tool_name: String },
    AdmissionRejected { tool_name: String, outcome: String },
    ToolResult { tool_name: String, outcome: String },
}

#[derive(Default)]
pub struct AdmissionGate {
    pub entered: Notify,
    pub release: Notify,
}

#[derive(Default)]
pub struct SettlementGate {
    pub entered: Notify,
    pub dropped: AtomicBool,
    pub caller: Mutex<Option<&'static str>>,
    pub read_scope: Option<fn() -> Option<&'static str>>,
}

#[derive(Clone, Default)]
pub struct RecordingHook {
    pub log: Arc<Mutex<Vec<RecordedCall>>>,
    pub deny_dispatch: bool,
    pub admission_gate: Option<Arc<AdmissionGate>>,
    pub settlement_gate: Option<Arc<SettlementGate>>,
}

impl RecordingHook {
    fn log(&self, call: RecordedCall) {
        self.log
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(call);
    }

    pub fn calls(&self) -> Vec<RecordedCall> {
        self.log
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

#[async_trait]
impl SessionHook for RecordingHook {
    type Error = std::convert::Infallible;

    async fn on_completion_call_with_context(
        &self,
        prompt: &Message,
        _history: &[Message],
        _context: Option<&Message>,
    ) -> HookAction {
        self.log(RecordedCall::CompletionCall {
            prompt: prompt.rag_text().unwrap_or_default(),
        });
        HookAction::Continue
    }

    async fn on_tool_call(
        &self,
        tool_name: &str,
        _tool_call_id: Option<String>,
        _internal_call_id: &str,
        _args: &str,
        _context: &ToolCallEnvelope,
    ) -> ToolCallHookAction {
        self.log(RecordedCall::ToolCall {
            tool_name: tool_name.to_string(),
        });
        if let Some(gate) = &self.admission_gate {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
        if self.deny_dispatch {
            ToolCallHookAction::Terminate {
                reason: "dispatch not acknowledged".to_owned(),
            }
        } else {
            ToolCallHookAction::Continue
        }
    }

    async fn on_tool_admission_rejected(
        &self,
        tool_name: &str,
        _tool_call_id: Option<String>,
        _internal_call_id: &str,
        _args: &str,
        outcome: &ToolOutcome,
    ) -> HookAction {
        self.log(RecordedCall::AdmissionRejected {
            tool_name: tool_name.to_string(),
            outcome: outcome.model_facing_text().to_string(),
        });
        HookAction::Continue
    }

    async fn on_tool_result(
        &self,
        tool_name: &str,
        _tool_call_id: Option<String>,
        _internal_call_id: &str,
        _args: &str,
        outcome: &ToolOutcome,
    ) -> ToolResultHookAction {
        if let Some(gate) = &self.settlement_gate {
            struct Dropped(Arc<SettlementGate>);
            impl Drop for Dropped {
                fn drop(&mut self) {
                    self.0.dropped.store(true, Ordering::SeqCst);
                }
            }
            let _guard = Dropped(gate.clone());
            *gate.caller.lock().unwrap() = gate.read_scope.and_then(|read| read());
            gate.entered.notify_one();
            std::future::pending::<()>().await;
        }
        self.log(RecordedCall::ToolResult {
            tool_name: tool_name.to_string(),
            outcome: outcome.model_facing_text().to_string(),
        });
        ToolResultHookAction::Continue
    }

    async fn foreground_live_output_writer(
        &self,
        internal_call_id: &str,
    ) -> crate::live_output::LiveToolOutputWriter {
        crate::live_output::LiveToolOutputRegistry::default()
            .writer_for(internal_call_id.to_string())
            .await
    }

    async fn session_id(&self) -> Option<String> {
        Some("in-memory-session".to_string())
    }

    async fn register_stream_tool_call_identity(
        &self,
        _internal_call_id: &str,
        _result_id: &str,
        _call_id: Option<&str>,
    ) {
    }
}
