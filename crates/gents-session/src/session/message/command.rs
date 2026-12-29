use gents_protocol::tool_names::{is_help_argv, AgentVerb};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::discovery::SessionFilter;
use super::inspection::ReadView;
use super::{
    AgentInterruptArgs, AgentListArgs, AgentMessageArgs, AgentMessageDelivery, AgentNewArgs,
    AgentSessionListArgs, AgentSessionReadArgs, TaskBody,
};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentToolParams {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AgentCommandError {
    pub path: &'static str,
    pub message: String,
}

impl AgentCommandError {
    pub fn new(path: &'static str, message: impl Into<String>) -> Self {
        Self {
            path,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum AgentCommand {
    Help(Option<String>),
    List(AgentListArgs),
    New(AgentNewArgs),
    Message(AgentMessageArgs),
    Sessions(AgentSessionListArgs),
    Read(AgentSessionReadArgs),
    Interrupt(AgentInterruptArgs),
    Stop(AgentInterruptArgs),
    Resume(AgentInterruptArgs),
}

pub fn agent_advertised_verbs(can_new: bool) -> Vec<&'static str> {
    let mut verbs = vec!["list"];
    if can_new {
        verbs.push("new");
    }
    verbs.extend([
        "message",
        "sessions",
        "read",
        "interrupt",
        "stop",
        "resume",
        "help",
    ]);
    verbs
}

fn known_verbs(can_new: bool) -> String {
    let verbs = agent_advertised_verbs(can_new);
    let (last, rest) = verbs.split_last().expect("agent verbs include help");
    format!("{}, or {last}", rest.join(", "))
}

fn reject_unknown_options(
    options: &Map<String, Value>,
    allowed: &[&str],
    verb: &str,
) -> Result<(), AgentCommandError> {
    for key in options.keys() {
        if !allowed.contains(&key.as_str()) {
            let expected = if allowed.is_empty() {
                "none".to_owned()
            } else {
                allowed.join(", ")
            };
            return Err(AgentCommandError::new(
                "/options",
                format!(
                    "unknown option '{key}' for agent {verb}; allowed options: {expected}. Call agent with {{\"argv\":[\"help\",\"{verb}\"]}} for usage."
                ),
            ));
        }
    }
    Ok(())
}

fn positional_or_option_string(
    argv: &[String],
    options: &Map<String, Value>,
    option_key: &str,
    path: &'static str,
    verb: &str,
) -> Result<String, AgentCommandError> {
    if argv.len() > 2 {
        let extra_hint = match verb {
            "new" => "; pass the prompt in options.prompt (or options.message)",
            "message" => "; pass the message in options.message (or options.prompt)",
            _ => "",
        };
        return Err(AgentCommandError::new(
            "/argv",
            format!(
                "agent {verb} accepts at most one positional argument ({option_key}){extra_hint}"
            ),
        ));
    }
    let positional = argv.get(1).map(|value| value.trim().to_owned());
    let from_option = match options.get(option_key) {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.trim().to_owned()),
        Some(_) => {
            return Err(AgentCommandError::new(
                path,
                format!("options.{option_key} must be a string"),
            ));
        }
    };
    let resolved = match (positional, from_option) {
        (Some(pos), Some(opt)) => {
            if pos != opt {
                return Err(AgentCommandError::new(
                    path,
                    format!(
                        "positional {option_key} '{pos}' conflicts with options.{option_key} '{opt}'"
                    ),
                ));
            }
            pos
        }
        (Some(pos), None) => pos,
        (None, Some(opt)) => opt,
        (None, None) => String::new(),
    };
    if resolved.is_empty() {
        return Err(AgentCommandError::new(
            path,
            format!("{option_key} is required"),
        ));
    }
    Ok(resolved)
}

fn optional_string(
    options: &Map<String, Value>,
    key: &str,
    path: &'static str,
) -> Result<Option<String>, AgentCommandError> {
    match options.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(AgentCommandError::new(
            path,
            format!("options.{key} must be a string"),
        )),
    }
}

fn optional_prompt_or_message(
    options: &Map<String, Value>,
) -> Result<Option<String>, AgentCommandError> {
    let prompt = optional_string(options, "prompt", "/options/prompt")?;
    let message = optional_string(options, "message", "/options/message")?;
    match (prompt, message) {
        (Some(_), Some(_)) => Err(AgentCommandError::new(
            "/options",
            "provide at most one of options.prompt or options.message",
        )),
        (Some(value), None) | (None, Some(value)) => Ok(Some(value)),
        (None, None) => Ok(None),
    }
}

fn optional_task_body(options: &Map<String, Value>) -> Result<Option<TaskBody>, AgentCommandError> {
    if matches!(options.get("task"), Some(Value::String(_))) {
        return Err(AgentCommandError::new(
            "/options/task",
            "options.task expects a structured TaskBody object (e.g. {\"task_id\": \"...\"}), not a string; pass plain text in options.prompt or options.message instead",
        ));
    }
    optional_typed(options, "task", "/options/task")
}

fn optional_typed<T>(
    options: &Map<String, Value>,
    key: &str,
    path: &'static str,
) -> Result<Option<T>, AgentCommandError>
where
    T: serde::de::DeserializeOwned,
{
    match options.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|error| {
                AgentCommandError::new(path, format!("invalid options.{key}: {error}"))
            }),
    }
}

fn help_topic(argv: &[String]) -> Option<String> {
    match argv {
        [first] if first == "help" || first == "--help" || first == "-h" => None,
        [first, topic, ..] if first == "help" => {
            let trimmed = topic.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        [verb, ..] => {
            let trimmed = verb.trim();
            (!trimmed.is_empty() && trimmed != "--help" && trimmed != "-h")
                .then(|| trimmed.to_owned())
        }
        [] => None,
    }
}

impl AgentToolParams {
    pub fn verb(&self) -> AgentVerb {
        AgentVerb::classify_argv(&self.argv)
    }

    pub fn parse(&self) -> Result<AgentCommand, AgentCommandError> {
        self.parse_for(true)
    }

    pub fn parse_for(&self, can_new: bool) -> Result<AgentCommand, AgentCommandError> {
        if self.argv.is_empty() {
            return Err(AgentCommandError::new(
                "/argv",
                format!("argv must start with a verb: {}", known_verbs(can_new)),
            ));
        }
        if is_help_argv(&self.argv) {
            if !self.options.is_empty() {
                return Err(AgentCommandError::new(
                    "/options",
                    "help takes no options; call agent with {\"argv\":[\"help\"]}",
                ));
            }
            return Ok(AgentCommand::Help(help_topic(&self.argv)));
        }
        match self.verb() {
            AgentVerb::List => {
                if self.argv.len() > 1 {
                    return Err(AgentCommandError::new(
                        "/argv",
                        "agent list takes no positional arguments",
                    ));
                }
                reject_unknown_options(&self.options, &[], "list")?;
                Ok(AgentCommand::List(AgentListArgs {}))
            }
            AgentVerb::New => {
                if !can_new {
                    return Err(AgentCommandError::new(
                        "/argv/0",
                        format!(
                            "agent new is not enabled for this agent (no configured targets); expected {}. Call agent with {{\"argv\":[\"help\"]}}.",
                            known_verbs(can_new)
                        ),
                    ));
                }
                reject_unknown_options(
                    &self.options,
                    &["agent", "prompt", "message", "task", "title"],
                    "new",
                )?;
                let agent = positional_or_option_string(
                    &self.argv,
                    &self.options,
                    "agent",
                    "/agent",
                    "new",
                )?;
                let prompt = optional_prompt_or_message(&self.options)?;
                let task = optional_task_body(&self.options)?;
                let title = optional_string(&self.options, "title", "/options/title")?;
                Ok(AgentCommand::New(AgentNewArgs {
                    agent,
                    prompt,
                    task,
                    title,
                }))
            }
            AgentVerb::Message => {
                if self
                    .options
                    .get("title")
                    .is_some_and(|value| !value.is_null())
                {
                    return Err(AgentCommandError::new(
                        "/options/title",
                        "option 'title' is only valid for agent new (to name a new session), not agent message (which sends to an existing session); omit 'title' and resend agent message, or use agent new to start a new titled session",
                    ));
                }
                reject_unknown_options(
                    &self.options,
                    &["session_id", "message", "prompt", "task", "delivery"],
                    "message",
                )?;
                let session_id = positional_or_option_string(
                    &self.argv,
                    &self.options,
                    "session_id",
                    "/session_id",
                    "message",
                )?;
                let message = optional_prompt_or_message(&self.options)?;
                let task = optional_task_body(&self.options)?;
                let delivery: Option<AgentMessageDelivery> =
                    optional_typed(&self.options, "delivery", "/options/delivery")?;
                Ok(AgentCommand::Message(AgentMessageArgs {
                    session_id,
                    message,
                    task,
                    delivery,
                }))
            }
            AgentVerb::Sessions => {
                if self.argv.len() > 1 {
                    return Err(AgentCommandError::new(
                        "/argv",
                        "agent sessions takes no positional arguments",
                    ));
                }
                const FILTER_KEYS: &[&str] = &[
                    "agent",
                    "status",
                    "relationship",
                    "caused_by_trigger_id",
                    "caused_by_correlation",
                    "created_after",
                    "updated_after",
                    "include_archived",
                ];
                reject_unknown_options(
                    &self.options,
                    &[
                        "filter",
                        "cursor",
                        "limit",
                        "agent",
                        "status",
                        "relationship",
                        "caused_by_trigger_id",
                        "caused_by_correlation",
                        "created_after",
                        "updated_after",
                        "include_archived",
                    ],
                    "sessions",
                )?;
                let has_nested = self
                    .options
                    .get("filter")
                    .is_some_and(|value| !value.is_null());
                let flat_filter_keys: Vec<&str> = FILTER_KEYS
                    .iter()
                    .copied()
                    .filter(|key| self.options.get(*key).is_some_and(|value| !value.is_null()))
                    .collect();
                if has_nested && !flat_filter_keys.is_empty() {
                    return Err(AgentCommandError::new(
                        "/options",
                        "pass filter fields either flat in options or inside options.filter, not both",
                    ));
                }
                let filter = if has_nested {
                    optional_typed::<SessionFilter>(&self.options, "filter", "/options/filter")?
                } else if !flat_filter_keys.is_empty() {
                    let mut map = Map::new();
                    for key in flat_filter_keys {
                        if let Some(value) = self.options.get(key) {
                            map.insert(key.to_owned(), value.clone());
                        }
                    }
                    let parsed: SessionFilter = serde_json::from_value(Value::Object(map))
                        .map_err(|error| {
                            AgentCommandError::new("/options", format!("invalid filter: {error}"))
                        })?;
                    Some(parsed)
                } else {
                    None
                };
                let cursor = optional_string(&self.options, "cursor", "/options/cursor")?;
                let limit: Option<usize> =
                    optional_typed(&self.options, "limit", "/options/limit")?;
                Ok(AgentCommand::Sessions(AgentSessionListArgs {
                    filter,
                    cursor,
                    limit,
                }))
            }
            AgentVerb::Read => {
                reject_unknown_options(
                    &self.options,
                    &["session_id", "view", "limit", "cursor", "request_id"],
                    "read",
                )?;
                // The positional slot is always a session id; a request id is
                // accepted only as options.request_id (ids are opaque, so
                // their shape cannot tell them apart).
                let request_id =
                    optional_string(&self.options, "request_id", "/options/request_id")?;
                let session_id = if self.argv.len() < 2
                    && matches!(self.options.get("session_id"), None | Some(Value::Null))
                {
                    if request_id.is_none() {
                        return Err(AgentCommandError::new(
                            "/session_id",
                            "session_id or options.request_id is required",
                        ));
                    }
                    None
                } else {
                    Some(positional_or_option_string(
                        &self.argv,
                        &self.options,
                        "session_id",
                        "/session_id",
                        "read",
                    )?)
                };
                let view: ReadView =
                    optional_typed(&self.options, "view", "/options/view")?.unwrap_or_default();
                let limit: Option<usize> =
                    optional_typed(&self.options, "limit", "/options/limit")?;
                let cursor = optional_string(&self.options, "cursor", "/options/cursor")?;
                Ok(AgentCommand::Read(AgentSessionReadArgs {
                    session_id,
                    view,
                    limit,
                    cursor,
                    request_id,
                }))
            }
            AgentVerb::Interrupt => {
                reject_unknown_options(&self.options, &["session_id"], "interrupt")?;
                let session_id = positional_or_option_string(
                    &self.argv,
                    &self.options,
                    "session_id",
                    "/session_id",
                    "interrupt",
                )?;
                Ok(AgentCommand::Interrupt(AgentInterruptArgs { session_id }))
            }
            AgentVerb::Stop => {
                reject_unknown_options(&self.options, &["session_id"], "stop")?;
                let session_id = positional_or_option_string(
                    &self.argv,
                    &self.options,
                    "session_id",
                    "/session_id",
                    "stop",
                )?;
                Ok(AgentCommand::Stop(AgentInterruptArgs { session_id }))
            }
            AgentVerb::Resume => {
                reject_unknown_options(&self.options, &["session_id"], "resume")?;
                let session_id = positional_or_option_string(
                    &self.argv,
                    &self.options,
                    "session_id",
                    "/session_id",
                    "resume",
                )?;
                Ok(AgentCommand::Resume(AgentInterruptArgs { session_id }))
            }
            AgentVerb::Help => unreachable!("handled by is_help_argv"),
            AgentVerb::Unknown => {
                let verb = self.argv.first().map(String::as_str).unwrap_or("");
                Err(AgentCommandError::new(
                    "/argv/0",
                    format!(
                        "unknown agent verb '{verb}'; expected {}. Call agent with {{\"argv\":[\"help\"]}}.",
                        known_verbs(can_new)
                    ),
                ))
            }
        }
    }
}

pub fn parse_agent_command_str(args: &str) -> Result<AgentCommand, AgentCommandError> {
    parse_agent_command_str_for(args, true)
}

pub fn parse_agent_command_str_for(
    args: &str,
    can_new: bool,
) -> Result<AgentCommand, AgentCommandError> {
    let params: AgentToolParams = serde_json::from_str(args).map_err(|error| {
        AgentCommandError::new("/", format!("invalid agent arguments: {error}"))
    })?;
    params.parse_for(can_new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_message_accepts_prompt_alias_and_rejects_duplicate_body_keys() {
        let parsed = parse_agent_command_str(
            r#"{"argv":["message","sess-1"],"options":{"prompt":"check status","delivery":"steer"}}"#,
        )
        .expect("prompt alias should parse");
        match parsed {
            AgentCommand::Message(args) => {
                assert_eq!(args.session_id, "sess-1");
                assert_eq!(args.message.as_deref(), Some("check status"));
                assert_eq!(args.delivery, Some(AgentMessageDelivery::Steer));
                assert!(args.body().is_ok());
            }
            other => panic!("expected Message, got {other:?}"),
        }

        for raw in [
            r#"{"argv":["new","agent-1"],"options":{"prompt":"hi","message":"hello"}}"#,
            r#"{"argv":["message","sess-1"],"options":{"message":"hi","prompt":"hello"}}"#,
        ] {
            let both_err = parse_agent_command_str(raw).unwrap_err();
            assert_eq!(both_err.path, "/options");
            assert!(
                both_err
                    .message
                    .contains("provide at most one of options.prompt or options.message"),
                "{both_err}"
            );
        }

        let prompt_and_task = parse_agent_command_str(
            r#"{"argv":["message","sess-1"],"options":{"prompt":"hi","task":{"task_id":"t-1"}}}"#,
        )
        .expect("shape parses before body invariant check");
        match prompt_and_task {
            AgentCommand::Message(args) => {
                let err = args.body().err().expect("prompt + task must be rejected");
                assert!(
                    err.contains("provide exactly one of message or task"),
                    "{err}"
                );
            }
            other => panic!("expected Message, got {other:?}"),
        }
    }

    #[test]
    fn agent_new_and_message_give_clear_hints_for_extra_positional_and_string_task() {
        let extra_new =
            parse_agent_command_str(r#"{"argv":["new","helper","do the work"]}"#).unwrap_err();
        assert_eq!(extra_new.path, "/argv");
        assert!(extra_new.message.contains("options.prompt"), "{extra_new}");

        let extra_msg =
            parse_agent_command_str(r#"{"argv":["message","sess-1","check status"]}"#).unwrap_err();
        assert_eq!(extra_msg.path, "/argv");
        assert!(extra_msg.message.contains("options.message"), "{extra_msg}");

        let title_on_msg = parse_agent_command_str(
            r#"{"argv":["message","sess-1"],"options":{"message":"hi","title":"bad"}}"#,
        )
        .unwrap_err();
        assert_eq!(title_on_msg.path, "/options/title");
        assert!(title_on_msg.message.contains("agent new"), "{title_on_msg}");

        let string_task = parse_agent_command_str(
            r#"{"argv":["new","helper"],"options":{"task":"do the work"}}"#,
        )
        .unwrap_err();
        assert_eq!(string_task.path, "/options/task");
        assert!(
            string_task.message.contains("TaskBody")
                && string_task.message.contains("options.prompt"),
            "{string_task}"
        );
    }
}
