use gents_protocol::tool_names::DB_TOOL_NAME;
use std::sync::Arc;

use anyhow::anyhow;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use serde_json::{json, Map, Value};

/// Bounds an individual field value included in model-facing query results.
pub const MAX_FIELD_STRING_BYTES: usize = 2_000;

fn field_truncation_marker(shown_bytes: usize, original_bytes: usize) -> String {
    format!(
        " [truncated: showed {} of {} bytes]",
        shown_bytes, original_bytes
    )
}

pub fn truncate_field_strings(value: &mut serde_json::Value) -> bool {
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
pub use command::QueryCommandError;
mod field_page;
pub use field_page::{utf8_page, Utf8PageError};
mod native_filter;
mod relation;
mod search;
mod truncation_sidecar;
pub use command::{build_paged_query, execute_command, query_help, render_result, QueryParams};
pub use native_filter::validate_filter;
pub mod query;
pub mod render;
pub mod schema;

pub use bounded::BoundedQueryTool;
pub use query::{
    build_query, expand_collection_scope_aliases, is_restricted_field, next_page_offset,
    page_hit_cap, resolve_page_limit, CollectionScope, DefraQueryParams, PageLimitDecision,
    AGENT_CONFIG_QUERY_COLLECTIONS, AGENT_CONFIG_SCOPE_ALIAS, DEFAULT_LIMIT, MAX_LIMIT, MAX_OFFSET,
};
pub use render::render_filter;
pub use schema::{diagnose_failed_query, unknown_collection_message};

#[derive(Debug)]
pub struct DefraQueryError {
    rendered: String,
    source: Option<anyhow::Error>,
}

impl DefraQueryError {
    fn from_source(rendered: String, source: anyhow::Error) -> Self {
        Self {
            rendered,
            source: Some(source),
        }
    }

    pub fn is_store_unavailable(&self) -> bool {
        self.source.as_ref().is_some_and(|error| {
            gents_store::config_client::is_transient_store_failure_in(error.as_ref())
        })
    }
}

impl std::fmt::Display for DefraQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.rendered)
    }
}

impl std::error::Error for DefraQueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|error| error.as_ref() as &(dyn std::error::Error + 'static))
    }
}

impl From<anyhow::Error> for DefraQueryError {
    fn from(error: anyhow::Error) -> Self {
        Self {
            rendered: format!("{error:#}"),
            source: Some(error),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct QueryHelpCapabilities {
    pub(crate) has_schema: bool,
    pub(crate) holds_tools: bool,
    pub(crate) tenant_bounded: bool,
}

#[cfg(feature = "embedded-node")]
#[derive(Clone)]
pub struct DefraQueryTool {
    node: Arc<EmbeddedNode>,
    node_did: Option<String>,
    caller_access: Option<gents_store::config_client::ConfigAccess>,
    scope: CollectionScope,
    actor: ::identity::Did,
    /// Whether the calling agent holds the `tools` category of `config`,
    /// which decides who a refused write verb is told can grant writes.
    holds_tools: bool,
    has_schema: bool,
    tenant_bounded: bool,
    write_collections: std::collections::BTreeSet<String>,
}

/// Encode `QueryParams` as arguments to the unified `db` tool (`argv: ["query", ...]`).
pub fn db_query_args(args: &QueryParams) -> Value {
    let mut argv = Vec::with_capacity(args.argv.len() + 1);
    argv.push("query".to_owned());
    argv.extend(args.argv.iter().cloned());
    let mut options: Map<String, Value> = args.options.clone();
    if let Some(collection) = &args.collection {
        options.insert("collection".to_owned(), Value::String(collection.clone()));
    }
    if options.is_empty() {
        json!({"argv": argv})
    } else {
        json!({"argv": argv, "options": options})
    }
}

#[cfg(feature = "embedded-node")]
impl DefraQueryTool {
    /// Every query runs as `actor`: a read without an identity skips document ACP.
    pub fn new(node: Arc<EmbeddedNode>, scope: CollectionScope, actor: ::identity::Did) -> Self {
        Self {
            node,
            node_did: None,
            caller_access: None,
            scope,
            actor,
            holds_tools: false,
            has_schema: false,
            tenant_bounded: false,
            write_collections: Default::default(),
        }
    }
    pub fn with_tools_category(mut self, held: bool) -> Self {
        self.holds_tools = held;
        self
    }
    pub fn with_node_did(mut self, node_did: impl Into<String>) -> Self {
        self.node_did = Some(node_did.into());
        self
    }
    pub fn with_caller_access(mut self, access: gents_store::config_client::ConfigAccess) -> Self {
        self.caller_access = Some(access);
        self
    }
    pub fn with_schema_tool(mut self, has_schema: bool) -> Self {
        self.has_schema = has_schema;
        self
    }
    pub fn with_tenant_bounded(mut self, bounded: bool) -> Self {
        self.tenant_bounded = bounded;
        self
    }
    pub fn with_write_collections(mut self, collections: impl IntoIterator<Item = String>) -> Self {
        self.write_collections = collections.into_iter().collect();
        self
    }

    pub async fn call_query(
        &self,
        args: QueryParams,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<String, DefraQueryError> {
        if let Some(verb) = command::write_verb(&args) {
            let datastore = match (&self.caller_access, &self.node_did) {
                (Some(access), Some(node_did)) => {
                    crate::defra_tools::defra_write::load_caller_datastore(
                        access,
                        node_did,
                        self.actor.as_str(),
                    )
                    .await
                }
                _ => None,
            };
            let effective_writable = args
                .collection
                .as_deref()
                .is_some_and(|name| !name.is_empty() && self.write_collections.contains(name));
            return Err(anyhow!("{}", json!({
                "error": format!("db query only reads; it has no {verb} command. Writes go through db mutate"),
                "recovery": crate::defra_tools::defra_write::write_grant_guidance(
                    datastore.as_ref(),
                    args.collection.as_slice(),
                    effective_writable,
                    self.holds_tools,
                ),
            })).into());
        }
        let help_caps = QueryHelpCapabilities {
            has_schema: self.has_schema,
            holds_tools: self.holds_tools,
            tenant_bounded: self.tenant_bounded,
        };
        let result = gents_store::config_client::ConfigAccess::transact_local_readonly(
            &self.node,
            Some(self.actor.clone()),
            "application_query",
            |txn| {
                Box::pin(command::execute_typed_command(
                    txn,
                    &args,
                    &self.scope,
                    None,
                    help_caps,
                ))
            },
        )
        .await;
        match result {
            Ok(value) => render_result(value).map_err(Into::into),
            Err(error @ command::QueryCommandError::Discovery(_)) => {
                let next_argv = if self.has_schema {
                    json!(["schema", "collection", "list"])
                } else {
                    json!(["query", "fields"])
                };
                Err(anyhow!(
                    "{}",
                    json!({"error": format!("{error:#}"), "recovery": {"tool": DB_TOOL_NAME, "args": {"argv": next_argv}}})
                )
                .into())
            }
            Err(command::QueryCommandError::Refused(refusal)) => Err(anyhow!(
                "{}",
                json!({"error":refusal.message,"recovery":refusal.next_call})
            )
            .into()),
            Err(error) => {
                let error = error.erased();
                let topic = args
                    .argv
                    .first()
                    .filter(|command| {
                        query_help(Some(command), self.has_schema, self.holds_tools).is_ok()
                    })
                    .map(String::as_str)
                    .unwrap_or("find");
                Err(DefraQueryError::from_source(
                    json!({"error":format!("{error:#}"),"recovery":{"tool":DB_TOOL_NAME,"args":{"argv":["help","query",topic]}}})
                        .to_string(),
                    error,
                ))
            }
        }
    }
}

#[cfg(feature = "embedded-node")]
pub fn build_defra_query_tool(
    node: Arc<EmbeddedNode>,
    scope: CollectionScope,
    actor: ::identity::Did,
    holds_tools: bool,
) -> DefraQueryTool {
    DefraQueryTool::new(node, scope, actor).with_tools_category(holds_tools)
}

pub use query::collect_filter_field_keys;
