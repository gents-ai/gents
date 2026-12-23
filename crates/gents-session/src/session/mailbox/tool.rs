use std::sync::Arc;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use gents_documents::mailbox_write_decl::{
    MailboxAction, MailboxKind, MailboxNotificationPolicy, NotificationIdentity, MAILBOX_TOOL_NAME,
};
use gents_loop::tool::ToolDefinition;
use gents_protocol::mailbox_question::{
    MailboxQuestion, MAILBOX_QUESTION_MAX_OPTIONS, MAILBOX_QUESTION_VERSION,
};
use gents_protocol::operations::mailbox::{
    MailboxListInput, MailboxListScope, MailboxOperationError, MailboxUpdateInput,
};
use gents_store::config_client::ConfigAccess;

use super::{
    nonempty, recipient, stamp_notification_with_source, FileMailboxItemArgs, MailboxAnswerScope,
    MailboxSourceKind, MailboxStampContext, MAILBOX_CLOSE_COLLECTIONS, NO_RECIPIENT,
};
use crate::operations::mailbox as ops;

const DEFAULT_LIST_LIMIT: usize = 20;
const MAX_LIST_LIMIT: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum MailboxToolError {
    #[error("{reason}; next call: {MAILBOX_TOOL_NAME} {call}")]
    Guided { reason: String, call: Value },
    #[error("{0:#}; next call: {MAILBOX_TOOL_NAME} {{\"argv\":[\"help\"]}}")]
    Other(#[from] anyhow::Error),
}

impl MailboxToolError {
    fn guided(reason: impl Into<String>, call: Value) -> Self {
        Self::Guided {
            reason: reason.into(),
            call,
        }
    }

    fn from_operation(error: MailboxOperationError, item_id: Option<&str>) -> Self {
        let call = match &error {
            MailboxOperationError::ItemMissing
            | MailboxOperationError::ItemAmbiguous
            | MailboxOperationError::NotOpen
            | MailboxOperationError::AlreadyActed
            | MailboxOperationError::UnknownStatus(_)
            | MailboxOperationError::UnknownAction(_)
            | MailboxOperationError::DismissalLost
            | MailboxOperationError::UpdateLost
            | MailboxOperationError::DeleteLost => json!({"argv":["list"]}),
            MailboxOperationError::NeedsAnswer => match item_id {
                Some(id) => json!({"argv":["get", id]}),
                None => json!({"argv":["help","dismiss"]}),
            },
            MailboxOperationError::NotAQuestion
            | MailboxOperationError::EmptyUpdate
            | MailboxOperationError::EmptyTitle
            | MailboxOperationError::InvalidDeadline(_)
            | MailboxOperationError::QuestionRequiresStructuredPayload
            | MailboxOperationError::Question(_) => json!({"argv":["help","update"]}),
            _ => json!({"argv":["help"]}),
        };
        Self::guided(error.to_string(), call)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxParams {
    pub argv: Vec<String>,
    #[serde(default)]
    pub options: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileOptions {
    title: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    payload: Option<String>,
    #[serde(default)]
    answer_scope: Option<MailboxAnswerScope>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskOptions {
    title: String,
    question: MailboxQuestion,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    answer_scope: Option<MailboxAnswerScope>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListOptions {
    #[serde(default)]
    scope: Option<MailboxListScope>,
    #[serde(default)]
    kind: Option<MailboxKind>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Clone)]
enum ParsedCommand {
    Help(Option<String>),
    File(FileOptions),
    Ask(AskOptions),
    List(ListOptions),
    Get(String),
    Update {
        item_id: String,
        input: MailboxUpdateInput,
    },
    Dismiss(String),
    Delete(String),
}

#[derive(Clone)]
pub struct MailboxTool {
    node: Arc<EmbeddedNode>,
    policy: MailboxNotificationPolicy,
    access: Option<ConfigAccess>,
    surface_source: Option<gents_documents::DatastoreToolSource>,
}

impl MailboxTool {
    pub fn new(node: Arc<EmbeddedNode>, policy: MailboxNotificationPolicy) -> Self {
        Self {
            node,
            policy,
            access: None,
            surface_source: None,
        }
    }

    pub fn with_access(mut self, access: ConfigAccess) -> Self {
        self.access = Some(access);
        self
    }

    pub fn with_surface_source(mut self, source: gents_documents::DatastoreToolSource) -> Self {
        self.surface_source = Some(source);
        self
    }

    fn require_access(&self) -> std::result::Result<&ConfigAccess, MailboxToolError> {
        self.access
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("mailbox tool requires managed Agent access").into())
    }

    fn help(&self, topic: Option<&str>) -> std::result::Result<String, MailboxToolError> {
        let policy = serde_json::to_string(&self.policy).expect("serialize policy");
        let text = match topic {
            None => format!(
                "Manage mailbox items under ACP. Call {{\"argv\":[VERB,...],\"options\"?:{{...}}}}. Verbs: file (or create), ask, list, get <id>, update <id>, dismiss <id>, delete <id>. Configured policy: {policy}. Runtime stamps ownership and provenance; never supply IDs or routing. Call [\"help\",VERB] for exact options and schemas."
            ),
            Some("file" | "create") => format!(
                "{{\"argv\":[\"file\"],\"options\":{{\"title\":\"...\",\"summary\"?:\"\",\"payload\"?:\"\",\"answer_scope\"?:\"requester_only\"|\"session_repliers\"}}}}. File a notification using the configured policy ({policy}). Runtime stamps requester, node, agent, session and provenance. Receipt reports outcome (created, reused, or updated) and the stored item. To ask the user a structured question, use [\"ask\"] instead (see [\"help\",\"ask\"])."
            ),
            Some("ask") => format!(
                "{{\"argv\":[\"ask\"],\"options\":{{\"title\":\"...\",\"summary\"?:\"\",\"answer_scope\"?:\"requester_only\"|\"session_repliers\",\"question\":{{\"version\":1|2|{MAILBOX_QUESTION_VERSION},\"prompt\":\"...\",\"options\":[{{\"id\":\"...\",\"label\":\"...\",\"description\"?:\"\",\"prompt\"?:\"\"}}],\"multi_select\"?:bool,\"recommended_order\"?:[ids],\"optional\"?:bool,\"allow_free_text\"?:bool}}}}}}. Files an ask/start_request item; an answer or explicit optional Skip arrives later in this session through its original signed reply. Filing never waits: keep working or end your turn to wait. Question versions: 1 = ordinary choices (2–{MAILBOX_QUESTION_MAX_OPTIONS} options), 2 = optional Skip or free-text-only (empty options with allow_free_text=true), {MAILBOX_QUESTION_VERSION} = editable option.prompt (requires single-select + allow_free_text; answering is a preference, not direct worker dispatch) or recommended_order (every option id once, best first; requires multi_select; suggestions never select or submit). Omit payload when passing question."
            ),
            Some("list") => r#"{"argv":["list"],"options":{"scope"?:"waiting"|"all","kind"?:"ask"|"gate"|"finished"|"failed"|"flag","session_id"?:"...","limit"?:20}}. List mailbox items readable through DefraDB ACP, newest first. scope defaults to "waiting" (open items only); "all" includes closed items. limit is 1–100 (default 20)."#.to_owned(),
            Some("get") => r#"{"argv":["get",ITEM_ID]} (or options.item_id). Inspect one mailbox item readable through DefraDB ACP."#.to_owned(),
            Some("update") => r#"{"argv":["update",ITEM_ID],"options":{"title"?:"...","summary"?:"..."|null,"payload"?:"..."|null,"question"?:{...},"deadline_at"?:"RFC3339"|null}} (or options.item_id). Edit mutable content fields of an open item under ACP. At least one mutable field is required; pass null to clear summary, payload, or deadline_at. Question items (ask/start_request) accept structured question updates rather than raw payload; non-question items accept payload rather than question. Ownership, provenance, kind, action, and status never change through update."#.to_owned(),
            Some("dismiss") => r#"{"argv":["dismiss",ITEM_ID]} (or options.item_id). Dismiss an open item under ACP. Already-closed items return unchanged. Modern v2/v3 questions require a signed reply (answer or explicit Skip) and cannot be dismissed."#.to_owned(),
            Some("delete") => r#"{"argv":["delete",ITEM_ID]} (or options.item_id). Delete a creator-owned mailbox item under ACP (requires delete-document node permission and creator ownership; otherwise use dismiss). Acted items carry a reply link and cannot be deleted."#.to_owned(),
            Some(other) => {
                return Err(MailboxToolError::guided(
                    format!(
                        "unknown mailbox help topic {other:?}; topics: file, ask, list, get, update, dismiss, delete"
                    ),
                    json!({"argv":["help"]}),
                ));
            }
        };
        Ok(serde_json::to_string(&json!({"help": text})).context("serialize mailbox help")?)
    }

    async fn run_non_filing(
        &self,
        command: ParsedCommand,
    ) -> std::result::Result<String, MailboxToolError> {
        match command {
            ParsedCommand::Help(topic) => self.help(topic.as_deref()),
            ParsedCommand::List(options) => {
                let access = self.require_access()?;
                let limit = options.limit.unwrap_or(DEFAULT_LIST_LIMIT);
                if !(1..=MAX_LIST_LIMIT).contains(&limit) {
                    return Err(MailboxToolError::guided(
                        format!("limit must be 1 through {MAX_LIST_LIMIT}"),
                        json!({"argv":["help","list"]}),
                    ));
                }
                let scope = options.scope.unwrap_or(MailboxListScope::Waiting);
                let mut items = ops::list(
                    access,
                    &MailboxListInput {
                        scope,
                        node_did: None,
                        requester_did: None,
                    },
                )
                .await
                .map_err(|error| MailboxToolError::from_operation(error, None))?;
                if let Some(kind) = options.kind {
                    items.retain(|item| item.kind == kind.as_str());
                }
                if let Some(session_id) = options
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    items.retain(|item| item.session_id.as_deref() == Some(session_id));
                }
                let total = items.len();
                items.truncate(limit);
                Ok(crate::session::output_render::render(
                    &json!({
                        "items": items,
                        "count": items.len(),
                        "total": total,
                        "scope": scope,
                    }),
                    &["items", "count", "total", "scope"],
                )
                .context("serialize mailbox list")?)
            }
            ParsedCommand::Get(item_id) => {
                let access = self.require_access()?;
                let item = ops::get(access, &item_id)
                    .await
                    .map_err(|error| MailboxToolError::from_operation(error, Some(&item_id)))?;
                Ok(
                    crate::session::output_render::render(&json!({"item": item}), &["item"])
                        .context("serialize mailbox item")?,
                )
            }
            ParsedCommand::Update { item_id, input } => {
                let access = self.require_access()?;
                let item =
                    ops::update_with_source(access, &item_id, &input, self.surface_source.as_ref())
                        .await
                        .map_err(|error| MailboxToolError::from_operation(error, Some(&item_id)))?;
                Ok(crate::session::output_render::render(
                    &json!({"item": item, "outcome": "updated"}),
                    &["item", "outcome"],
                )
                .context("serialize mailbox update")?)
            }
            ParsedCommand::Dismiss(item_id) => {
                let access = self.require_access()?;
                let item = ops::dismiss_with_source(access, &item_id, self.surface_source.as_ref())
                    .await
                    .map_err(|error| MailboxToolError::from_operation(error, Some(&item_id)))?;
                Ok(
                    crate::session::output_render::render(&json!({"item": item}), &["item"])
                        .context("serialize mailbox dismiss")?,
                )
            }
            ParsedCommand::Delete(item_id) => {
                let access = self.require_access()?;
                let deleted =
                    ops::delete_with_source(access, &item_id, self.surface_source.as_ref())
                        .await
                        .map_err(|error| MailboxToolError::from_operation(error, Some(&item_id)))?;
                Ok(crate::session::output_render::render(
                    &json!({"deleted": deleted}),
                    &["deleted"],
                )
                .context("serialize mailbox delete")?)
            }
            ParsedCommand::File(_) | ParsedCommand::Ask(_) => Err(MailboxToolError::Other(
                anyhow::anyhow!("mailbox file/ask requires an admitted request context"),
            )),
        }
    }

    async fn run_filing(
        &self,
        command: ParsedCommand,
        request: &gents_loop::tool::ToolRequestContext,
    ) -> std::result::Result<String, MailboxToolError> {
        let access = self.require_access()?;
        let requester_did = recipient::observed_recipient(&self.node, access, request)
            .await?
            .context(NO_RECIPIENT)?;
        let request_id = request.request_id.clone();
        let context = MailboxStampContext {
            requester_did,
            node_did: request.node_did.clone(),
            agent_did: request.agent_did.clone(),
            session_id: Some(request.session_id.clone()),
        };
        self.policy.validate()?;
        let (
            identity,
            event_id,
            kind,
            action,
            expected_collection,
            title,
            summary,
            payload,
            answer_scope,
        ) = match command {
            ParsedCommand::Ask(ask) => {
                let filing = QuestionFiling::from_ask(&ask, &request_id).map_err(|error| {
                    MailboxToolError::guided(format!("{error:#}"), json!({"argv":["help","ask"]}))
                })?;
                (
                    &NotificationIdentity::Event,
                    filing.event_id,
                    MailboxKind::Ask,
                    MailboxAction::StartRequest,
                    None,
                    ask.title,
                    ask.summary,
                    Some(filing.payload),
                    ask.answer_scope.unwrap_or_default(),
                )
            }
            ParsedCommand::File(file) => {
                let event_id = match self.policy.identity {
                    NotificationIdentity::Event => notice_event_id(&request_id, &file)?,
                    NotificationIdentity::Condition { .. } => request_id.clone(),
                };
                (
                    &self.policy.identity,
                    event_id,
                    self.policy.kind,
                    self.policy.action,
                    self.policy.expected_collection.clone(),
                    file.title,
                    file.summary,
                    file.payload,
                    file.answer_scope.unwrap_or_default(),
                )
            }
            other => return self.run_non_filing(other).await,
        };
        let source_id = identity.source_id(
            &context.node_did,
            &context.requester_did,
            &context.agent_did,
            &event_id,
        )?;
        let receipt = stamp_notification_with_source(
            &self.node,
            access,
            &context,
            FileMailboxItemArgs {
                kind,
                action,
                title,
                summary,
                payload,
                source_kind: MailboxSourceKind::Agent,
                source_id,
                session_id: None,
                request_id: Some(request_id),
                cause_doc_id: request.caused_by_source_doc_id.clone(),
                expected_collection,
                parent_item_id: None,
                deadline_at: None,
                answer_scope,
            },
            identity,
            MAILBOX_CLOSE_COLLECTIONS,
            self.surface_source.as_ref(),
        )
        .await?;
        Ok(
            crate::session::output_render::render(&receipt, &["item", "outcome"])
                .context("serialize notification receipt")?,
        )
    }
}

impl gents_loop::tool::Tool for MailboxTool {
    const NAME: &'static str = MAILBOX_TOOL_NAME;
    type Error = MailboxToolError;
    type Args = MailboxParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: MAILBOX_TOOL_NAME.to_string(),
            description: format!(
                "Manage mailbox items under ACP. Call {{\"argv\":[VERB,...],\"options\"?:{{...}}}}. Verbs: file, ask, list, get <id>, update <id>, dismiss <id>, delete <id>, help [verb]. Policy: {}. Filing never waits; use [\"help\",\"ask\"] for the question schema.",
                serde_json::to_string(&self.policy).expect("serialize policy")
            ),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["argv"],
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "description": "Command words, e.g. [\"file\"], [\"ask\"], [\"list\"], [\"get\",ID], [\"update\",ID], [\"dismiss\",ID], [\"delete\",ID], [\"help\",\"ask\"]."
                    },
                    "options": {
                        "type": "object",
                        "additionalProperties": true,
                        "description": "Named options for the verb (see [\"help\",VERB])."
                    }
                }
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> std::result::Result<Self::Output, Self::Error> {
        let command = parse_command(args)?;
        self.run_non_filing(command).await
    }

    async fn call_with_request(
        &self,
        args: Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
        request: &gents_loop::tool::ToolRequestContext,
    ) -> std::result::Result<Self::Output, Self::Error> {
        let command = parse_command(args)?;
        match command {
            ParsedCommand::File(_) | ParsedCommand::Ask(_) => {
                self.run_filing(command, request).await
            }
            other => self.run_non_filing(other).await,
        }
    }
}

fn parse_command(params: MailboxParams) -> std::result::Result<ParsedCommand, MailboxToolError> {
    let words: Vec<&str> = params.argv.iter().map(String::as_str).collect();
    if words.is_empty() {
        return Err(MailboxToolError::guided(
            "argv requires a mailbox verb: file, ask, list, get, update, dismiss, delete, or help",
            json!({"argv":["help"]}),
        ));
    }
    if words[0] == "help" || words.last() == Some(&"--help") {
        if !params.options.is_empty() {
            return Err(MailboxToolError::guided(
                "help does not accept options",
                json!({"argv":["help"]}),
            ));
        }
        let topic = if words.as_slice() == ["--help"] {
            None
        } else if words[0] == "help" {
            if words.len() > 2 {
                return Err(MailboxToolError::guided(
                    "help accepts at most one topic",
                    json!({"argv":["help"]}),
                ));
            }
            words.get(1).copied().map(str::to_owned)
        } else {
            if words.len() != 2 {
                return Err(MailboxToolError::guided(
                    "help accepts at most one topic",
                    json!({"argv":["help"]}),
                ));
            }
            Some(words[0].to_owned())
        };
        return Ok(ParsedCommand::Help(topic));
    }
    let mut options = params.options;
    match words.as_slice() {
        ["file" | "create"] => {
            if options.contains_key("question") {
                return Err(MailboxToolError::guided(
                    "pass question with verb \"ask\", not \"file\"",
                    json!({"argv":["help","ask"]}),
                ));
            }
            let file: FileOptions =
                serde_json::from_value(Value::Object(options)).map_err(|error| {
                    MailboxToolError::guided(
                        format!("invalid mailbox file options: {error}"),
                        json!({"argv":["help","file"]}),
                    )
                })?;
            Ok(ParsedCommand::File(file))
        }
        ["ask"] => {
            if options.contains_key("payload") {
                return Err(MailboxToolError::guided(
                    "a question is the item's payload; omit `payload` when calling ask",
                    json!({"argv":["help","ask"]}),
                ));
            }
            let ask: AskOptions =
                serde_json::from_value(Value::Object(options)).map_err(|error| {
                    MailboxToolError::guided(
                        format!("invalid mailbox ask options: {error}"),
                        json!({"argv":["help","ask"]}),
                    )
                })?;
            Ok(ParsedCommand::Ask(ask))
        }
        ["list"] => {
            let list: ListOptions =
                serde_json::from_value(Value::Object(options)).map_err(|error| {
                    MailboxToolError::guided(
                        format!("invalid mailbox list options: {error}"),
                        json!({"argv":["help","list"]}),
                    )
                })?;
            Ok(ParsedCommand::List(list))
        }
        ["get"] | ["get", _] => {
            let item_id = take_item_id("get", words.get(1).copied(), &mut options)?;
            if !options.is_empty() {
                return Err(MailboxToolError::guided(
                    "mailbox get does not accept extra options",
                    json!({"argv":["help","get"]}),
                ));
            }
            Ok(ParsedCommand::Get(item_id))
        }
        ["dismiss"] | ["dismiss", _] => {
            let item_id = take_item_id("dismiss", words.get(1).copied(), &mut options)?;
            if !options.is_empty() {
                return Err(MailboxToolError::guided(
                    "mailbox dismiss does not accept extra options",
                    json!({"argv":["help","dismiss"]}),
                ));
            }
            Ok(ParsedCommand::Dismiss(item_id))
        }
        ["delete"] | ["delete", _] => {
            let item_id = take_item_id("delete", words.get(1).copied(), &mut options)?;
            if !options.is_empty() {
                return Err(MailboxToolError::guided(
                    "mailbox delete does not accept extra options",
                    json!({"argv":["help","delete"]}),
                ));
            }
            Ok(ParsedCommand::Delete(item_id))
        }
        ["update"] | ["update", _] => {
            let item_id = take_item_id("update", words.get(1).copied(), &mut options)?;
            let input = parse_update_options(options)?;
            Ok(ParsedCommand::Update { item_id, input })
        }
        _ => Err(MailboxToolError::guided(
            format!("unknown mailbox command {:?}", words.join(" ")),
            json!({"argv":["help"]}),
        )),
    }
}

fn take_item_id(
    verb: &str,
    positional: Option<&str>,
    options: &mut Map<String, Value>,
) -> std::result::Result<String, MailboxToolError> {
    let from_options = match options.remove("item_id") {
        None => None,
        Some(Value::String(value)) => Some(value),
        Some(_) => {
            return Err(MailboxToolError::guided(
                "options.item_id must be a non-empty string",
                json!({"argv":["help", verb]}),
            ));
        }
    };
    let chosen = match (positional, from_options) {
        (Some(pos), Some(opt)) if pos.trim() != opt.trim() => {
            return Err(MailboxToolError::guided(
                "item_id in argv conflicts with options.item_id; send one of them",
                json!({"argv":["help", verb]}),
            ));
        }
        (Some(pos), _) => pos.to_owned(),
        (None, Some(opt)) => opt,
        (None, None) => {
            return Err(MailboxToolError::guided(
                format!("mailbox {verb} requires an item_id"),
                json!({"argv":["list"]}),
            ));
        }
    };
    let trimmed = chosen.trim().to_owned();
    if trimmed.is_empty() {
        return Err(MailboxToolError::guided(
            format!("mailbox {verb} requires a non-empty item_id"),
            json!({"argv":["list"]}),
        ));
    }
    Ok(trimmed)
}

fn parse_nullable_string(
    field: &str,
    value: Value,
) -> std::result::Result<Option<String>, MailboxToolError> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(nonempty(Some(text))),
        _ => Err(MailboxToolError::guided(
            format!("options.{field} must be a string or null"),
            json!({"argv":["help","update"]}),
        )),
    }
}

fn parse_update_options(
    mut options: Map<String, Value>,
) -> std::result::Result<MailboxUpdateInput, MailboxToolError> {
    const ALLOWED: &[&str] = &["title", "summary", "payload", "question", "deadline_at"];
    if let Some(unknown) = options.keys().find(|key| !ALLOWED.contains(&key.as_str())) {
        return Err(MailboxToolError::guided(
            format!(
                "options.{unknown} cannot be edited via mailbox update; mutable fields: {ALLOWED:?}"
            ),
            json!({"argv":["help","update"]}),
        ));
    }
    let title = match options.remove("title") {
        None => None,
        Some(Value::String(text)) => Some(text),
        Some(_) => {
            return Err(MailboxToolError::guided(
                "options.title must be a non-empty string",
                json!({"argv":["help","update"]}),
            ));
        }
    };
    let summary = match options.remove("summary") {
        None => None,
        Some(value) => Some(parse_nullable_string("summary", value)?),
    };
    let payload = match options.remove("payload") {
        None => None,
        Some(value) => Some(parse_nullable_string("payload", value)?),
    };
    let deadline_at = match options.remove("deadline_at") {
        None => None,
        Some(value) => Some(parse_nullable_string("deadline_at", value)?),
    };
    let question = match options.remove("question") {
        None => None,
        Some(value) => {
            let parsed: MailboxQuestion = serde_json::from_value(value).map_err(|error| {
                MailboxToolError::guided(
                    format!("invalid options.question: {error}"),
                    json!({"argv":["help","ask"]}),
                )
            })?;
            Some(parsed)
        }
    };
    if question.is_some() && payload.is_some() {
        return Err(MailboxToolError::guided(
            "pass either question or payload in mailbox update, not both",
            json!({"argv":["help","update"]}),
        ));
    }
    Ok(MailboxUpdateInput {
        title,
        summary,
        payload,
        question,
        deadline_at,
    })
}

fn notice_event_id(request_id: &str, file: &FileOptions) -> Result<String> {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(
        serde_json::to_vec(&(
            file.title.trim(),
            file.summary.as_deref().map(str::trim),
            file.payload.as_deref(),
        ))
        .context("digest notice")?,
    );
    let notice_key: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("{request_id}:notice:{notice_key}"))
}

struct QuestionFiling {
    event_id: String,
    payload: String,
}

impl QuestionFiling {
    fn from_ask(ask: &AskOptions, request_id: &str) -> Result<Self> {
        ask.question.validate()?;
        let payload = serde_json::to_string(&ask.question).context("serialize mailbox question")?;
        use sha2::Digest;
        let digest = sha2::Sha256::digest(
            serde_json::to_vec(&(ask.title.trim(), &payload)).context("digest question")?,
        );
        let question_key: String = digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Self {
            event_id: format!("{request_id}:question:{question_key}"),
            payload,
        })
    }
}
