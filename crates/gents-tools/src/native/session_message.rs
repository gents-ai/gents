use anyhow::anyhow;
use gents_documents::tool_limits::{
    DEFAULT_WAIT_PROCESS_TIMEOUT_SECS, MAX_WAIT_PROCESS_TIMEOUT_SECS,
};
use gents_documents::AgentToolConfig;
use gents_loop::tool::{Tool, ToolCallEnvelope, ToolDefinition, ToolFootprint};
use gents_protocol::tool_names::{AGENT_TOOL_NAME, PROCESS_TOOL_NAME};
use gents_session::session::message::{AgentCommand, AgentToolParams};
use gents_session::session::tool_output_rows::{
    BackgroundToolArgs, ProcessCommand, ProcessToolParams,
};
use serde_json::{json, Value};

use crate::surface::BackgroundToolConfig;

use super::shared::ToolError;

const SESSION_SERVICE_ID: &str = "session";
const PROCESS_SERVICE_ID: &str = "process";

#[derive(Clone)]
pub(super) struct AgentTool {
    config: AgentToolConfig,
}

#[derive(Clone)]
pub(super) struct ProcessTool {
    config: BackgroundToolConfig,
}

impl AgentTool {
    pub(super) fn new(config: AgentToolConfig) -> Self {
        Self { config }
    }

    pub(crate) fn advertised_verbs(&self) -> Vec<&'static str> {
        gents_session::session::message::agent_advertised_verbs(self.config.agent_new_enabled())
    }

    fn allowed_target_names(&self) -> Vec<String> {
        self.config
            .targets
            .iter()
            .map(|target| target.name.clone())
            .collect()
    }
}

impl ProcessTool {
    pub(super) fn new(config: BackgroundToolConfig) -> Self {
        Self { config }
    }

    fn validate_spawn(&self, args: &BackgroundToolArgs) -> Result<(), ToolError> {
        let tool_name = args.tool_name.trim();
        if tool_name.is_empty() {
            return Err(background_invalid_arguments_error(
                PROCESS_TOOL_NAME,
                "/options/tool",
                "tool is required",
            ));
        }
        if !self.config.allowlist.iter().any(|name| name == tool_name) {
            return Err(background_tool_not_allowed_error(
                PROCESS_TOOL_NAME,
                "/options/tool",
                tool_name,
                format!("tool '{tool_name}' is not allowed for backgrounding by this agent"),
                self.config.allowlist.clone(),
            ));
        }
        Ok(())
    }
}

fn argv_options_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "argv": {
                "type": "array",
                "items": { "type": "string" },
                "minItems": 1,
                "description": "Command words: [verb, ...positional]."
            },
            "options": {
                "type": "object",
                "additionalProperties": true,
                "description": "Named options for the verb. Call argv=[\"help\", verb] for details."
            }
        },
        "required": ["argv"],
        "additionalProperties": false
    })
}

pub fn render_agent_help(topic: Option<&str>, config: &AgentToolConfig) -> String {
    let can_new = config.agent_new_enabled();
    let advertised = gents_session::session::message::agent_advertised_verbs(can_new);
    let non_help_verbs: Vec<&str> = advertised
        .iter()
        .copied()
        .filter(|verb| *verb != "help")
        .collect();
    let targets: Vec<Value> = config
        .targets
        .iter()
        .map(|target| {
            json!({
                "name": target.name,
                "description": target.description.as_deref().unwrap_or(""),
            })
        })
        .collect();
    let valid_verbs = non_help_verbs.join(", ");
    let payload = match topic.map(str::trim) {
        None | Some("") | Some("help") => {
            let verb_entries = |verb: &str| -> Option<Value> {
                Some(match verb {
                    "list" => json!("argv=[\"list\"] — list configured agents."),
                    "new" => json!("argv=[\"new\", \"<agent>\"] options={prompt|message|task, title?} — start a delegated session in the background."),
                    "message" => json!("argv=[\"message\", \"<session_id>\"] options={message|prompt|task, delivery?} — send a message to a reachable session."),
                    "sessions" => json!("argv=[\"sessions\"] options={filter?|agent|status|relationship|..., cursor?, limit?} — list reachable sessions."),
                    "read" => json!("argv=[\"read\", \"<session_id>\"] options={view?, limit?, cursor?, request_id?} — inspect a session (last, recent, status); or argv=[\"read\"] options={request_id, view?} to read a request by its id alone."),
                    "interrupt" => json!("argv=[\"interrupt\", \"<session_id>\"] — interrupt the current turn and pause its Goal."),
                    "stop" => json!("argv=[\"stop\", \"<session_id>\"] — stop a same-node session, drain queued requests, and pause its Goal."),
                    "resume" => json!("argv=[\"resume\", \"<session_id>\"] — clear the stop latch and resume a paused same-node session."),
                    _ => return None,
                })
            };
            let verbs: serde_json::Map<String, Value> = non_help_verbs
                .iter()
                .filter_map(|verb| verb_entries(verb).map(|entry| ((*verb).to_owned(), entry)))
                .collect();
            if can_new {
                json!({
                    "ok": true,
                    "tool": AGENT_TOOL_NAME,
                    "summary": "Delegate to and control agent sessions. new/message run in the background and return a receipt immediately; end your turn so the answer arrives as a message here. When delegating an operational write to a role agent, wait for the role agent to finish rather than performing the write yourself. To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids.",
                    "verbs": verbs,
                    "allowed_targets": targets,
                    "next_call": { "tool": AGENT_TOOL_NAME, "arguments": { "argv": ["help", "new"] } }
                })
            } else {
                json!({
                    "ok": true,
                    "tool": AGENT_TOOL_NAME,
                    "summary": "Control and inspect agent sessions. message runs in the background and returns a receipt immediately; end your turn so the answer arrives as a message here. To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids.",
                    "verbs": verbs,
                    "next_call": { "tool": AGENT_TOOL_NAME, "arguments": { "argv": ["help", "message"] } }
                })
            }
        }
        Some("list") => json!({
            "ok": true,
            "verb": "list",
            "usage": { "argv": ["list"] },
            "description": if can_new {
                "List configured agents you can start with agent new, with their names and descriptions. To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids."
            } else {
                "List configured agent delegation targets (none configured for this agent). To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids."
            },
            "options": {}
        }),
        Some("new") if can_new => json!({
            "ok": true,
            "verb": "new",
            "usage": { "argv": ["new", "<agent>"], "options": { "prompt": "..." } },
            "description": "Start an agent on a task in the background. Its answer arrives later as a message here, after any helpers it starts report. A completed turn can have an active Goal. Use sessions output with tool_call_doc_id for the full result. Returns session_id, request_id, and tool_call_id immediately; end your turn instead of polling. Kill the call with process cancel. When workflow (gents/dynamic_workflows) is enabled via script, use it for named background jobs or multi-helper fan-out. To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids.",
            "options": {
                "agent": "Target agent name (may also be passed positionally as argv[1]).",
                "prompt": "Text prompt to send (provide exactly one of prompt/message or task).",
                "message": "Alias for prompt when prompt is omitted.",
                "task": "{ task_id: string, input?: object } — configured Task to render and attach Goal if declared.",
                "title": "Optional title for the new session."
            },
            "allowed_targets": targets
        }),
        Some("message") => json!({
            "ok": true,
            "verb": "message",
            "usage": { "argv": ["message", "<session_id>"], "options": { "message": "...", "delivery": "queue" } },
            "description": "Send a message to a reachable agent session (never an agent name, this conversation, or the session that started you). Returns request_id, delivery, and tool_call_id immediately; the answer arrives later. The completion reports the turn separately from any Goal. Use sessions output with tool_call_doc_id for the full result.",
            "options": {
                "session_id": "Target session_id (may also be passed positionally as argv[1]).",
                "message": "Text message to send (provide exactly one of message/prompt or task).",
                "prompt": "Alias for message when message is omitted.",
                "task": "{ task_id: string, input?: object } — configured Task to render.",
                "delivery": "queue (default) | steer (next tool boundary) | interrupt (interrupt active turn before delivery when authorized; use only for urgent work, otherwise queue)."
            }
        }),
        Some("sessions") => json!({
            "ok": true,
            "verb": "sessions",
            "usage": { "argv": ["sessions"], "options": { "status": "busy", "limit": 20 } },
            "description": "Find existing sessions you may message (plus the session that started you, which heads page 1 outside limit and accepts no messages). Archived sessions are hidden by default. Each row's request_id and lifecycle_state name the running request (null when idle); latest_request_id and latest_request_lifecycle_state name the newest request, including queued and finished ones (null when this node has none or cannot read it).",
            "options": {
                "agent": "Filter by target name or agent ID.",
                "status": "busy | idle.",
                "relationship": "started_by_you | started_you | messaged | messaged_you | same_node | allowed_target.",
                "caused_by_trigger_id": "Filter by trigger ID.",
                "caused_by_correlation": "Filter by correlation ID.",
                "created_after": "RFC 3339 timestamp.",
                "updated_after": "RFC 3339 timestamp.",
                "include_archived": "boolean (default false).",
                "filter": "Optional nested object holding the same filter fields.",
                "cursor": "next_cursor from a previous page.",
                "limit": "integer 1..=100 (default 20)."
            }
        }),
        Some("read") => json!({
            "ok": true,
            "verb": "read",
            "usage": { "argv": ["read", "<session_id>"], "options": { "view": "last" } },
            "usage_by_request_id": { "argv": ["read"], "options": { "request_id": "<request_id>", "view": "last" } },
            "description": "Inspect a reachable session. last returns the latest assistant message and request state; recent pages backward through bounded text/tool summaries; status shows work in flight, queued steering, and Goal. With options.request_id and no session_id, reads the one same-node session that owns a request you made (last or status only).",
            "options": {
                "session_id": "Target session_id (may also be passed positionally as argv[1]). Optional when request_id is given.",
                "view": "last (default) | recent | status. recent needs session_id.",
                "limit": "integer 1..=6 (default 6, for recent).",
                "cursor": "next_cursor from a previous recent page for this session (needs session_id).",
                "request_id": "Optional request_id to inspect a specific request and its messages even after newer requests exist. Alone, it finds its own session; with session_id, a request of another session gives request: null."
            }
        }),
        Some("interrupt") => json!({
            "ok": true,
            "verb": "interrupt",
            "usage": { "argv": ["interrupt", "<session_id>"] },
            "description": "Interrupt the current turn and pause its Goal, preserving ordinary queued messages. Allowed for sessions you started and same-node trigger-started sessions.",
            "options": {
                "session_id": "Target session_id (may also be passed positionally as argv[1])."
            }
        }),
        Some("stop") => json!({
            "ok": true,
            "verb": "stop",
            "usage": { "argv": ["stop", "<session_id>"] },
            "description": "Stop a same-node session, drain its queued requests, and pause its Goal until agent resume is called. Inspect agent read with view=\"status\" before assuming settlement completed. Remote sessions are not supported.",
            "options": {
                "session_id": "Target session_id (may also be passed positionally as argv[1])."
            }
        }),
        Some("resume") => json!({
            "ok": true,
            "verb": "resume",
            "usage": { "argv": ["resume", "<session_id>"] },
            "description": "Resume a same-node session previously paused by agent interrupt or agent stop, clearing the stop latch and resuming eligible Goal work. Remote sessions are not supported.",
            "options": {
                "session_id": "Target session_id (may also be passed positionally as argv[1])."
            }
        }),
        Some(other) => json!({
            "ok": false,
            "failure_class": "invalid_tool_arguments",
            "message": format!("unknown agent help topic '{other}'; valid verbs: {valid_verbs}"),
            "next_call": { "tool": AGENT_TOOL_NAME, "arguments": { "argv": ["help"] } }
        }),
    };
    serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":true}"#.to_owned())
}

pub fn render_process_help(topic: Option<&str>, allowlist: &[String]) -> String {
    let payload = match topic.map(str::trim) {
        None | Some("") | Some("help") => json!({
            "ok": true,
            "tool": PROCESS_TOOL_NAME,
            "summary": "Spawn and manage session-scoped background processes (stopped on runtime exit; not for detached daemons). Completed processes notify you automatically — for long-running builds/tests (>30-60s), end your turn to yield to the automatic background-completion wake rather than chaining repeated process wait calls (which risks request lease expiry).",
            "verbs": {
                "spawn": "argv=[\"spawn\", \"<tool>\"] options={arguments?: object} — run an allowlisted tool in the background and return a process handle.",
                "wait": "argv=[\"wait\", \"<handle>\"] options={timeout_secs?|timeout_ms?} — short bounded wait for a spawned process handle (never cancels on timeout; do not chain waits for long builds/tests — end your turn for the async wake).",
                "read": "argv=[\"read\", \"<handle>\"] options={offset?, max_tokens?} — read an incremental byte-addressed slice of combined stdout+stderr.",
                "list": "argv=[\"list\"] options={status?, limit?} — list manageable background processes in this session.",
                "cancel": "argv=[\"cancel\", \"<handle>\"] options={reason?} — cancel a running background process, agent session-message call, or plugin job."
            },
            "allowed_tools": allowlist,
            "next_call": { "tool": PROCESS_TOOL_NAME, "arguments": { "argv": ["help", "spawn"] } }
        }),
        Some("spawn") => json!({
            "ok": true,
            "verb": "spawn",
            "usage": { "argv": ["spawn", "<tool>"], "options": { "arguments": {} } },
            "description": "Spawn a session-scoped background process by running an allowlisted tool. Stopped automatically when the runtime exits — do not use for detached daemons meant to outlive the runtime. Returns a tool_call_id handle immediately. You are notified automatically when it completes.",
            "options": {
                "tool": "Allowlisted tool name (may also be passed positionally as argv[1]).",
                "arguments": "JSON object of arguments passed to the target tool (default {})."
            },
            "allowed_tools": allowlist
        }),
        Some("wait") => json!({
            "ok": true,
            "verb": "wait",
            "usage": { "argv": ["wait", "<handle>"], "options": { "timeout_secs": DEFAULT_WAIT_PROCESS_TIMEOUT_SECS } },
            "description": format!(
                "Wait up to timeout_secs for a background process started by process spawn to finish. Rejects handles from agent new, agent message, or workflow calls (inspect delegated sessions with sessions or agent read instead). Wait timeout, caller interruption, or caller deadline returns status \"running\" without cancelling the process. Default {DEFAULT_WAIT_PROCESS_TIMEOUT_SECS}s, max {MAX_WAIT_PROCESS_TIMEOUT_SECS}s. For long-running builds/tests, avoid chaining multiple wait calls (which burns turn budget and risks lease expiry); end your turn and let the automatic background-completion wake resume you."
            ),
            "options": {
                "handle": "Process handle returned by process spawn (may also be passed positionally as argv[1]).",
                "timeout_secs": format!("integer 1..={MAX_WAIT_PROCESS_TIMEOUT_SECS} (default {DEFAULT_WAIT_PROCESS_TIMEOUT_SECS})."),
                "timeout_ms": "Optional millisecond timeout alternative to timeout_secs (rounded up to whole seconds)."
            }
        }),
        Some("read") => json!({
            "ok": true,
            "verb": "read",
            "usage": { "argv": ["read", "<handle>"], "options": { "offset": 0, "max_tokens": 4096 } },
            "description": "Read an incremental byte-addressed slice of combined stdout+stderr for a manageable background process. Pass next_offset as offset until has_more is false. The exit code is in the final result returned by process wait.",
            "options": {
                "handle": "Process handle returned by process spawn or process list (may also be passed positionally as argv[1]).",
                "offset": "Byte cursor (integer >= 0, default 0).",
                "max_tokens": "Token budget for the slice (integer 64..=65536, default 4096; estimated as chars/4)."
            }
        }),
        Some("list") => json!({
            "ok": true,
            "verb": "list",
            "usage": { "argv": ["list"], "options": { "status": "running", "limit": 20 } },
            "description": "List background processes manageable by the current requester in this session, including processes started on earlier turns.",
            "options": {
                "status": "running (default) | terminal | all.",
                "limit": "integer 1..=50 (default 20)."
            }
        }),
        Some("cancel") => json!({
            "ok": true,
            "verb": "cancel",
            "usage": { "argv": ["cancel", "<handle>"], "options": { "reason": "..." } },
            "description": "Cancel a manageable running background process, delegated agent new/message call, or plugin job in this session.",
            "options": {
                "handle": "Process handle returned by process spawn, agent new/message, or process list (may also be passed positionally as argv[1]).",
                "reason": "Optional non-empty human-readable cancellation reason."
            }
        }),
        Some(other) => json!({
            "ok": false,
            "failure_class": "invalid_tool_arguments",
            "message": format!("unknown process help topic '{other}'; valid verbs: spawn, wait, read, list, cancel"),
            "next_call": { "tool": PROCESS_TOOL_NAME, "arguments": { "argv": ["help"] } }
        }),
    };
    serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":true}"#.to_owned())
}

impl Tool for AgentTool {
    const NAME: &'static str = AGENT_TOOL_NAME;

    type Error = ToolError;
    type Args = AgentToolParams;
    type Output = String;

    fn footprint(&self, args: &Self::Args, _context: &ToolCallEnvelope) -> ToolFootprint {
        if args.verb().is_read_footprint() {
            ToolFootprint::Read
        } else {
            ToolFootprint::Barrier
        }
    }

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let targets = self.allowed_target_names().join(", ");
        let can_new = self.config.agent_new_enabled();
        let verbs: Vec<String> = self
            .advertised_verbs()
            .into_iter()
            .map(|verb| match verb {
                "new" => format!("new <agent> (targets: {targets})"),
                "message" => "message <session_id>".to_owned(),
                "read" => "read <session_id> | read options.request_id".to_owned(),
                "interrupt" => "interrupt|stop|resume <session_id>".to_owned(),
                "stop" | "resume" => String::new(),
                "help" => "help [verb]".to_owned(),
                other => other.to_owned(),
            })
            .filter(|entry| !entry.is_empty())
            .collect();
        let description = if can_new {
            format!(
                "Delegate to and control agent sessions. Pass argv=[VERB, ...args] and optional options. Verbs: {}. new/message run in background; end turn for answer. To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids.",
                verbs.join(", ")
            )
        } else {
            format!(
                "Control and inspect agent sessions. Pass argv=[VERB, ...args] and optional options. Verbs: {}. message runs in background; end turn for answer. To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids.",
                verbs.join(", ")
            )
        };
        ToolDefinition {
            name: Self::NAME.to_owned(),
            description,
            parameters: argv_options_parameters(),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let command = args
            .parse_for(self.config.agent_new_enabled())
            .map_err(|error| invalid_arguments_error(Self::NAME, error.path, error.message))?;
        match command {
            AgentCommand::Help(topic) => Ok(render_agent_help(topic.as_deref(), &self.config)),
            AgentCommand::New(new_args) => {
                let agent = new_args.agent.trim();
                if self.config.target(agent).is_none() {
                    return Err(structured_error(json!({
                        "ok": false,
                        "failure_class": "tool_not_allowed",
                        "path": "/agent",
                        "message": format!("'{agent}' is not an allowed agent for this agent. To reach another agent, create an agent-target for it and add it to Tools.agents.target_ids."),
                        "retryable": false,
                        "service_id": SESSION_SERVICE_ID,
                        "tool_name": Self::NAME,
                        "allowed_agents": self.allowed_target_names()
                    })));
                }
                new_args
                    .body()
                    .map_err(|message| invalid_arguments_error(Self::NAME, "/", message))?;
                Err(not_yet_executable_error(Self::NAME))
            }
            AgentCommand::Message(msg_args) => {
                msg_args
                    .body()
                    .map_err(|message| invalid_arguments_error(Self::NAME, "/", message))?;
                Err(not_yet_executable_error(Self::NAME))
            }
            AgentCommand::Sessions(list_args) => {
                list_args
                    .validate()
                    .map_err(|error| invalid_arguments_error(Self::NAME, "/", error.to_string()))?;
                Err(not_yet_executable_error(Self::NAME))
            }
            AgentCommand::Read(read_args) => {
                read_args
                    .validate()
                    .map_err(|error| invalid_arguments_error(Self::NAME, "/", error.to_string()))?;
                Err(not_yet_executable_error(Self::NAME))
            }
            AgentCommand::List(_)
            | AgentCommand::Interrupt(_)
            | AgentCommand::Stop(_)
            | AgentCommand::Resume(_) => Err(not_yet_executable_error(Self::NAME)),
        }
    }
}

impl Tool for ProcessTool {
    const NAME: &'static str = PROCESS_TOOL_NAME;

    type Error = ToolError;
    type Args = ProcessToolParams;
    type Output = String;

    fn footprint(&self, args: &Self::Args, _context: &ToolCallEnvelope) -> ToolFootprint {
        if args.verb().is_read_footprint() {
            ToolFootprint::Read
        } else {
            ToolFootprint::Barrier
        }
    }

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let allowed = self.config.allowlist.join(", ");
        ToolDefinition {
            name: Self::NAME.to_owned(),
            description: format!(
                "Session-scoped background processes (stopped on runtime exit, not detached daemons). Verbs: spawn <tool> (allowed: {allowed}; options={{arguments}}), wait|read|cancel <handle>, list, help [verb]. For long builds/tests, end your turn for the automatic completion wake instead of chaining waits."
            ),
            parameters: argv_options_parameters(),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let command = args.parse().map_err(|error| {
            background_invalid_arguments_error(Self::NAME, error.path, error.message)
        })?;
        match command {
            ProcessCommand::Help(topic) => Ok(render_process_help(
                topic.as_deref(),
                &self.config.allowlist,
            )),
            ProcessCommand::Spawn(spawn) => {
                self.validate_spawn(&spawn)?;
                Err(background_not_yet_executable_error(Self::NAME))
            }
            ProcessCommand::Wait(_)
            | ProcessCommand::Read(_)
            | ProcessCommand::List(_)
            | ProcessCommand::Cancel(_) => Err(background_not_yet_executable_error(Self::NAME)),
        }
    }
}

fn invalid_arguments_error(tool_name: &str, path: &str, message: impl Into<String>) -> ToolError {
    structured_error(json!({
        "ok": false,
        "failure_class": "invalid_tool_arguments",
        "path": path,
        "message": message.into(),
        "retryable": false,
        "service_id": SESSION_SERVICE_ID,
        "tool_name": tool_name
    }))
}

fn not_yet_executable_error(tool_name: &str) -> ToolError {
    structured_error(json!({
        "ok": false,
        "failure_class": "service_unavailable",
        "path": "/",
        "message": format!("{tool_name} is registered but runs only through the session hook"),
        "retryable": true,
        "service_id": SESSION_SERVICE_ID,
        "tool_name": tool_name
    }))
}

fn background_invalid_arguments_error(
    tool_name: &str,
    path: &str,
    message: impl Into<String>,
) -> ToolError {
    structured_error(json!({
        "ok": false,
        "failure_class": "invalid_tool_arguments",
        "path": path,
        "message": message.into(),
        "retryable": false,
        "service_id": PROCESS_SERVICE_ID,
        "tool_name": tool_name
    }))
}

fn background_tool_not_allowed_error(
    tool_name: &str,
    path: &str,
    requested: &str,
    message: impl Into<String>,
    allowed_targets: Vec<String>,
) -> ToolError {
    structured_error(json!({
        "ok": false,
        "failure_class": "tool_not_allowed",
        "path": path,
        "requested": requested,
        "message": message.into(),
        "retryable": false,
        "service_id": PROCESS_SERVICE_ID,
        "tool_name": tool_name,
        "allowed_targets": allowed_targets
    }))
}

fn background_not_yet_executable_error(tool_name: &str) -> ToolError {
    structured_error(json!({
        "ok": false,
        "failure_class": "service_unavailable",
        "path": "/",
        "message": format!("{tool_name} is registered but runs only through the session hook"),
        "retryable": true,
        "service_id": PROCESS_SERVICE_ID,
        "tool_name": tool_name
    }))
}

fn structured_error(payload: Value) -> ToolError {
    ToolError::from(anyhow!(gents_session::session::output_render::render(
        &payload,
        &[]
    )
    .unwrap_or_else(|_| payload.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_documents::AgentTargetDocument;

    #[nuclei::test]
    async fn agent_and_process_definitions_are_compact_and_progressive() {
        let agent = AgentTool::new(AgentToolConfig {
            enabled: true,
            targets: vec![AgentTargetDocument {
                target_id: "t1".into(),
                node_did: "did:node".into(),
                name: "engineer".into(),
                target_node_did: "did:node".into(),
                agent_did: "did:agent".into(),
                description: Some("Helps with code".into()),
                tags: Vec::new(),
            }],
        });
        let agent_def = agent.definition(String::new()).await;
        let agent_json = serde_json::to_string(&agent_def).unwrap();
        assert_eq!(agent_def.name, AGENT_TOOL_NAME);
        assert!(agent_def.description.contains("targets: engineer"));
        assert!(
            agent_def
                .description
                .contains("create an agent-target for it and add it to Tools.agents.target_ids"),
            "{}",
            agent_def.description
        );
        assert!(
            agent_json.len() <= 800,
            "agent definition should stay compact (<=800B), got {}B: {agent_json}",
            agent_json.len()
        );

        let process = ProcessTool::new(BackgroundToolConfig {
            allowlist: vec!["bash".into(), "script".into()],
            ..Default::default()
        });
        let process_def = process.definition(String::new()).await;
        let process_json = serde_json::to_string(&process_def).unwrap();
        assert_eq!(process_def.name, PROCESS_TOOL_NAME);
        assert!(process_def.description.contains("allowed: bash, script"));
        assert!(process_def.description.contains("options={arguments}"));
        assert!(process_def.description.contains("not detached daemons"));
        assert!(
            process_json.len() <= 800,
            "process definition should stay compact (<=800B), got {}B: {process_json}",
            process_json.len()
        );
    }

    #[nuclei::test]
    async fn help_verbs_return_guidance_for_agent_and_process() {
        let agent = AgentTool::new(AgentToolConfig {
            enabled: true,
            targets: Vec::new(),
        });
        let out = agent
            .call(
                AgentToolParams {
                    argv: vec!["help".into(), "message".into()],
                    options: Default::default(),
                },
                &ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["verb"], "message");
        assert!(parsed["options"]["delivery"].is_string());

        let process = ProcessTool::new(BackgroundToolConfig {
            allowlist: vec!["bash".into()],
            ..Default::default()
        });
        let out = process
            .call(
                ProcessToolParams {
                    argv: vec!["help".into(), "wait".into()],
                    options: Default::default(),
                },
                &ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["verb"], "wait");
        assert!(parsed["description"]
            .as_str()
            .unwrap()
            .contains("agent new"));

        let spawn_help = process
            .call(
                ProcessToolParams {
                    argv: vec!["help".into(), "spawn".into()],
                    options: Default::default(),
                },
                &ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        let parsed_spawn: Value = serde_json::from_str(&spawn_help).unwrap();
        assert_eq!(parsed_spawn["ok"], true);
        assert_eq!(parsed_spawn["verb"], "spawn");
        assert!(parsed_spawn["description"]
            .as_str()
            .unwrap()
            .contains("detached daemons"));
    }

    #[nuclei::test]
    async fn read_help_examples_both_pass_argument_checks() {
        let agent = AgentTool::new(AgentToolConfig {
            enabled: true,
            targets: Vec::new(),
        });
        let envelope = ToolCallEnvelope::default();
        let call = |argv: Vec<String>, options: serde_json::Map<String, Value>| {
            agent.call(AgentToolParams { argv, options }, &envelope)
        };
        let help = call(vec!["help".into(), "read".into()], Default::default())
            .await
            .unwrap();
        let help: Value = serde_json::from_str(&help).unwrap();
        assert_eq!(help["verb"], "read");
        assert_eq!(help["usage"]["argv"], json!(["read", "<session_id>"]));
        assert_eq!(help["usage_by_request_id"]["argv"], json!(["read"]));
        assert_eq!(
            help["usage_by_request_id"]["options"]["request_id"],
            "<request_id>"
        );

        // Each example parses and validates; the tool then defers to the
        // session hook, which is the only place a read runs.
        for key in ["usage", "usage_by_request_id"] {
            let example = &help[key];
            let argv = serde_json::from_value(example["argv"].clone()).unwrap();
            let options = example["options"].as_object().unwrap().clone();
            let error = call(argv, options).await.unwrap_err().to_string();
            assert!(
                error.contains("runs only through the session hook"),
                "{key}: {error}"
            );
        }

        // Without either id the same call is refused as bad arguments.
        let error = call(vec!["read".into()], Default::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("session_id or options.request_id is required"),
            "{error}"
        );
    }

    #[test]
    fn generated_agent_and_process_verbs_match_classifier_and_footprints() {
        let agent = AgentTool::new(AgentToolConfig {
            enabled: true,
            targets: Vec::new(),
        });
        let envelope = ToolCallEnvelope::default();
        gents_lean_vocab::families::tool_policy_command_verbs_agent_verbs::replay(|argv| {
            let params = AgentToolParams {
                argv: argv.clone(),
                options: Default::default(),
            };
            let verb = params.verb();
            let args_json = serde_json::to_value(&params).unwrap();
            let is_session_message =
                gents_protocol::tool_names::is_session_message_call(AGENT_TOOL_NAME, &args_json);
            let is_agent_new =
                gents_protocol::tool_names::is_agent_new_call(AGENT_TOOL_NAME, &args_json);
            let is_read_footprint = agent.footprint(&params, &envelope) == ToolFootprint::Read;
            gents_lean_vocab::families::tool_policy_command_verbs_agent_verbs::AgentVerbOutput {
                verb: verb.as_str().to_owned(),
                is_session_message,
                is_agent_new,
                is_read_footprint,
            }
        });

        let process = ProcessTool::new(BackgroundToolConfig::default());
        gents_lean_vocab::families::tool_policy_command_verbs_process_verbs::replay(|argv| {
            let params = ProcessToolParams {
                argv: argv.clone(),
                options: Default::default(),
            };
            let verb = params.verb();
            let args_json = serde_json::to_value(&params).unwrap();
            let may_spawn_background =
                gents_protocol::tool_names::is_process_spawn_call(PROCESS_TOOL_NAME, &args_json);
            let is_wait_control =
                gents_protocol::tool_names::is_process_wait_call(PROCESS_TOOL_NAME, &args_json);
            let is_read_footprint = process.footprint(&params, &envelope) == ToolFootprint::Read;
            gents_lean_vocab::families::tool_policy_command_verbs_process_verbs::ProcessVerbOutput {
                verb: verb.as_str().to_owned(),
                may_spawn_background,
                is_wait_control,
                is_read_footprint,
            }
        });
    }

    #[nuclei::test]
    async fn agent_advertised_verbs_conform_to_lean() {
        use gents_lean_vocab::families::tool_policy_advertised_surface_agent_advertised_verbs as family;
        let cases = family::cases();
        assert_eq!(cases.len(), 2);
        let envelope = ToolCallEnvelope::default();

        for case in cases {
            let targets = if case.input.can_new {
                vec![AgentTargetDocument {
                    target_id: "t1".into(),
                    node_did: "did:node".into(),
                    name: "engineer".into(),
                    target_node_did: "did:node".into(),
                    agent_did: "did:agent".into(),
                    description: Some("Helps".into()),
                    tags: Vec::new(),
                }]
            } else {
                Vec::new()
            };
            let agent = AgentTool::new(AgentToolConfig {
                enabled: true,
                targets,
            });
            let advertised = agent.advertised_verbs();
            case.check(advertised.iter().map(|verb| (*verb).to_owned()).collect());

            let def = agent.definition(String::new()).await;
            let def_json = serde_json::to_string(&def).unwrap();
            assert!(
                def_json.len() <= 800,
                "agent definition must stay <= 800B, got {}B",
                def_json.len()
            );

            let help_json: Value = serde_json::from_str(
                &agent
                    .call(
                        AgentToolParams {
                            argv: vec!["help".into()],
                            options: Default::default(),
                        },
                        &envelope,
                    )
                    .await
                    .unwrap(),
            )
            .unwrap();
            let verbs_map = help_json["verbs"].as_object().unwrap();

            let empty_err = agent
                .call(
                    AgentToolParams {
                        argv: Vec::new(),
                        options: Default::default(),
                    },
                    &envelope,
                )
                .await
                .unwrap_err()
                .to_string();
            let unknown_err = agent
                .call(
                    AgentToolParams {
                        argv: vec!["bogus".into()],
                        options: Default::default(),
                    },
                    &envelope,
                )
                .await
                .unwrap_err()
                .to_string();
            let new_help: Value = serde_json::from_str(
                &agent
                    .call(
                        AgentToolParams {
                            argv: vec!["help".into(), "new".into()],
                            options: Default::default(),
                        },
                        &envelope,
                    )
                    .await
                    .unwrap(),
            )
            .unwrap();

            if !case.input.can_new {
                assert!(!def.description.contains("new "), "{}", def.description);
                assert!(!verbs_map.contains_key("new"), "{verbs_map:?}");
                assert!(!empty_err.contains(" new,"), "{empty_err}");
                assert!(!unknown_err.contains(" new,"), "{unknown_err}");
                assert_eq!(new_help["ok"], false, "{new_help}");

                // Grant must be checked BEFORE option validation when `new` is disabled.
                let disabled_new = agent
                    .call(
                        AgentToolParams {
                            argv: vec!["new".into(), "helper".into()],
                            options: serde_json::Map::from_iter([("bogus".into(), json!(true))]),
                        },
                        &envelope,
                    )
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(disabled_new.contains("not enabled"), "{disabled_new}");
                assert!(!disabled_new.contains("unknown option"), "{disabled_new}");
            } else {
                assert!(
                    def.description.contains("new <agent>"),
                    "{}",
                    def.description
                );
                assert!(verbs_map.contains_key("new"), "{verbs_map:?}");
                assert_eq!(new_help["ok"], true, "{new_help}");
                assert!(
                    new_help["description"]
                        .as_str()
                        .unwrap()
                        .contains("workflow (gents/dynamic_workflows)"),
                    "{new_help}"
                );
            }
            for verb in advertised {
                if verb == "help" {
                    assert!(def.description.contains("help"), "{}", def.description);
                } else {
                    assert!(verbs_map.contains_key(verb), "{verb}: {verbs_map:?}");
                    assert!(
                        def.description.contains(verb),
                        "{verb}: {}",
                        def.description
                    );
                }
            }
        }
    }
}
