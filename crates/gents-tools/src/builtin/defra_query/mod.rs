use gents_protocol::tool_names::DEFRA_QUERY_TOOL_NAME;
use std::sync::Arc;

use anyhow::anyhow;
use defra_node::Node as EmbeddedNode;
use gents_loop::tool::ToolDefinition;
use gents_loop::tool::{Tool, ToolDyn};
use serde_json::json;

/// Bounds an individual field value included in model-facing query results.
pub(crate) const MAX_FIELD_STRING_BYTES: usize = 2_000;

fn field_truncation_marker(shown_bytes: usize, original_bytes: usize) -> String {
    format!(
        " [truncated: showed {} of {} bytes]",
        shown_bytes, original_bytes
    )
}

pub(crate) fn truncate_field_strings(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(s) => {
            let original_bytes = s.len();
            if original_bytes > MAX_FIELD_STRING_BYTES {
                let truncated: String = s
                    .chars()
                    .scan(0usize, |acc, c| {
                        *acc += c.len_utf8();
                        if *acc <= MAX_FIELD_STRING_BYTES {
                            Some(c)
                        } else {
                            None
                        }
                    })
                    .collect();
                let marker = field_truncation_marker(truncated.len(), original_bytes);
                *s = format!("{}{}", truncated, marker);
                true
            } else {
                false
            }
        }
        serde_json::Value::Array(arr) => arr
            .iter_mut()
            .fold(false, |any, item| truncate_field_strings(item) | any),
        serde_json::Value::Object(map) => map
            .values_mut()
            .fold(false, |any, v| truncate_field_strings(v) | any),
        _ => false,
    }
}

pub mod bounded;
mod command;
#[cfg(test)]
pub(crate) use command::QueryCommandError;
mod field_page;
pub(crate) use field_page::{utf8_page, Utf8PageError};
mod native_filter;
mod relation;
mod search;
mod truncation_sidecar;
pub use command::{build_paged_query, execute_command, query_help, render_result, QueryParams};
pub use native_filter::validate_filter;
pub(crate) mod query;
pub mod render;
pub(crate) mod schema;

pub use bounded::BoundedQueryTool;
pub use query::{
    build_query, expand_collection_scope_aliases, is_restricted_field, CollectionScope,
    DefraQueryParams, AGENT_CONFIG_QUERY_COLLECTIONS, AGENT_CONFIG_SCOPE_ALIAS, DEFAULT_LIMIT,
    MAX_LIMIT,
};
pub use render::render_filter;
pub use schema::{diagnose_failed_query, unknown_collection_message};

#[derive(Debug)]
pub struct DefraQueryError(anyhow::Error);

impl std::fmt::Display for DefraQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for DefraQueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.root_cause())
    }
}

impl From<anyhow::Error> for DefraQueryError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

#[derive(Clone)]
pub struct DefraQueryTool {
    node: Arc<EmbeddedNode>,
    scope: CollectionScope,
    actor: Option<::identity::Did>,
    /// Whether the calling agent holds the `tools` category of `config`,
    /// which decides who a refused write verb is told can grant writes.
    holds_tools: bool,
}

impl DefraQueryTool {
    pub fn new(node: Arc<EmbeddedNode>, scope: CollectionScope) -> Self {
        Self {
            node,
            scope,
            actor: None,
            holds_tools: false,
        }
    }
    pub fn with_tools_category(mut self, held: bool) -> Self {
        self.holds_tools = held;
        self
    }
    pub fn with_actor(mut self, actor: ::identity::Did) -> Self {
        self.actor = Some(actor);
        self
    }
}

impl Tool for DefraQueryTool {
    const NAME: &'static str = DEFRA_QUERY_TOOL_NAME;
    type Error = DefraQueryError;
    type Args = QueryParams;
    type Output = String;
    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.into(),
            description: "Read documents. Put only the verb in argv (fields|find|count|search|explain|help) and the collection name in collection (never in argv). Run argv:[\"help\",VERB] for options. Config uses config; schemas use schema.".into(),
            parameters: json!({
                "type": "object",
                "required": ["argv"],
                "additionalProperties": false,
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "description": "Verb only: [\"fields\"|\"find\"|\"count\"|\"search\"|\"explain\"] or [\"help\",VERB]. Never put collection in argv."
                    },
                    "collection": {
                        "type": "string",
                        "description": "GraphQL collection name (omit for help; discover via schema collection list)."
                    },
                    "options": {
                        "type": "object",
                        "additionalProperties": true,
                        "description": "Verb options (find: {fields,filter?,order?,limit?,offset?}; count: {filter?}); see argv:[\"help\",VERB]."
                    }
                }
            }),
        }
    }
    async fn call(
        &self,
        args: Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<String, Self::Error> {
        if let Some(verb) = command::write_verb(&args) {
            return Err(anyhow!("{}", json!({
                "error": format!("query only reads; it has no {verb} command. Writes go through the write tool"),
                "recovery": crate::builtin::defra_write::write_grant_guidance(self.holds_tools, None, args.collection.as_slice()),
            })).into());
        }
        let result = if let Some(actor) = &self.actor {
            gents_store::config_client::ConfigAccess::transact_local_readonly(
                &self.node,
                Some(actor.clone()),
                "application_query",
                |txn| {
                    Box::pin(command::execute_typed_command(
                        txn,
                        &args,
                        &self.scope,
                        None,
                    ))
                },
            )
            .await
        } else {
            command::execute_typed_command(
                &gents_store::config_client::ConfigAccess::local(self.node.clone()),
                &args,
                &self.scope,
                None,
            )
            .await
        };
        match result {
            Ok(value) => render_result(value).map_err(Into::into),
            Err(error @ command::QueryCommandError::Discovery(_)) => Err(anyhow!("{}", json!({"error":format!("{error:#}"),"recovery":{"tool":"schema","args":{"argv":["collection","list"]}}})).into()),
            Err(command::QueryCommandError::Refused(refusal)) => Err(anyhow!("{}", json!({"error":refusal.message,"recovery":refusal.next_call})).into()),
            Err(error) => {
                let error = error.erased();
                Err(anyhow!("{}", json!({"error":format!("{error:#}"),"recovery":{"tool":"query","args":{"argv":["help",args.argv.first().filter(|command| query_help(Some(command)).is_ok()).map(String::as_str).unwrap_or("find")]}}})).into())
            }
        }
    }
}

pub fn build_defra_query_tool(
    node: Arc<EmbeddedNode>,
    scope: CollectionScope,
    actor: ::identity::Did,
    holds_tools: bool,
) -> Box<dyn ToolDyn> {
    Box::new(
        DefraQueryTool::new(node, scope)
            .with_actor(actor)
            .with_tools_category(holds_tools),
    )
}

#[cfg(test)]
mod tests;

pub use query::collect_filter_field_keys;
