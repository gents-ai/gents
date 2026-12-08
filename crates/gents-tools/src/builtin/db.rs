use std::sync::Arc;

use anyhow::{bail, Result};
use gents_loop::tool::{Tool, ToolCallEnvelope, ToolDefinition, ToolDyn, ToolFootprint};
use gents_protocol::tool_names::{db_is_read_footprint, is_help_argv, DB_TOOL_NAME};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::builtin::defra_query::{query_help, DefraQueryTool, QueryParams};
use crate::builtin::p2p::{P2pParams, P2pTool};
use crate::builtin::schema_help::{SchemaParams, SchemaTool};
use crate::skill_pointer::SkillPointers;

fn deserialize_options<'de, D>(deserializer: D) -> std::result::Result<Map<String, Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Map<String, Value>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DbParams {
    pub argv: Vec<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_options",
        skip_serializing_if = "Map::is_empty"
    )]
    pub options: Map<String, Value>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct DbError(String);

/// Canonical help text for `db mutate` (`argv: ["help", "mutate", COMMAND?]`),
/// shared by `DbTool` and `WriteTool`.
pub fn mutate_help(command: Option<&str>) -> Result<&'static str> {
    match command {
        None | Some("help") => Ok(
            "db mutate writes application documents within exact configured collection grants. \
             Commands: [\"mutate\",\"preview\",\"create\"|\"update\"|\"delete\"]; apply the returned next_call.args (in script: tools.db(preview.next_call.args)) after checking its effect. \
             Call [\"help\",\"mutate\",\"create\"|\"update\"|\"delete\"] for syntax. Configuration uses config; definitions use db schema.",
        ),
        Some("create") => Ok(
            "Preview with {argv:[\"mutate\",\"preview\",\"create\"],options:{collection:\"Shipment\",input:{reference:\"S1\",status:\"queued\"}}}. \
             Inspect effect and apply next_call.args (in script: tools.db(preview.next_call.args)). Input fields must exist in the native schema. Empty nillable lists become null; JSON scalar arrays remain JSON.",
        ),
        Some("update") => Ok(
            "Preview with {argv:[\"mutate\",\"preview\",\"update\"],options:{collection:\"Shipment\",filter:{reference:{_eq:\"S1\"}},max_targets:1,input:{status:\"delivered\"}}}. \
             A nonempty filter and max_targets 1–100 are required. Inspect targets, then apply next_call.args (in script: tools.db(preview.next_call.args)). Its digest binds input, schema and observed document versions; changed state requires a fresh preview.",
        ),
        Some("delete") => Ok(
            "Preview with {argv:[\"mutate\",\"preview\",\"delete\"],options:{collection:\"Shipment\",filter:{reference:{_eq:\"S1\"}},max_targets:1}}. \
             A nonempty filter and max_targets 1–100 are required. Inspect targets, then apply next_call.args (in script: tools.db(preview.next_call.args)). Zero matches or too many matches are refused. Changed state requires a fresh preview.",
        ),
        Some(_) => bail!("unknown mutate help command; call db with {{\"argv\":[\"help\",\"mutate\"]}}"),
    }
}

#[derive(Clone, Default)]
pub struct DbTool {
    schema: Option<SchemaTool>,
    query: Option<DefraQueryTool>,
    mutate: Option<Arc<dyn ToolDyn>>,
    p2p: Option<P2pTool>,
    holds_tools: bool,
    skill_pointers: Arc<SkillPointers>,
}

impl DbTool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_schema(schema: SchemaTool) -> Self {
        Self::new().with_schema(schema)
    }

    pub fn for_query(query: DefraQueryTool) -> Self {
        Self::new().with_query(query)
    }

    pub fn for_mutate(mutate: Arc<dyn ToolDyn>) -> Self {
        Self::new().with_mutate(mutate)
    }

    pub fn for_p2p(p2p: P2pTool) -> Self {
        Self::new().with_p2p(p2p)
    }

    pub fn with_schema(mut self, schema: SchemaTool) -> Self {
        self.schema = Some(schema);
        self
    }

    pub fn with_query(mut self, query: DefraQueryTool) -> Self {
        self.query = Some(query);
        self
    }

    pub fn with_mutate(mut self, mutate: Arc<dyn ToolDyn>) -> Self {
        self.mutate = Some(mutate);
        self
    }

    pub fn with_p2p(mut self, p2p: P2pTool) -> Self {
        self.p2p = Some(p2p);
        self
    }

    pub fn with_tools_category(mut self, held: bool) -> Self {
        self.holds_tools = held;
        self
    }

    pub fn with_skill_pointers(mut self, skill_pointers: Arc<SkillPointers>) -> Self {
        self.skill_pointers = skill_pointers;
        self
    }

    fn granted_subcommands(&self) -> Vec<&'static str> {
        let mut granted = Vec::new();
        if self.schema.is_some() {
            granted.push("schema");
        }
        if self.query.is_some() {
            granted.push("query");
        }
        if self.mutate.is_some() {
            granted.push("mutate");
        }
        if self.p2p.is_some() {
            granted.push("p2p");
        }
        granted
    }

    fn grant_recovery(&self) -> Value {
        if self.holds_tools {
            json!({"tool": "config", "args": {"argv": ["help", "tools"]}})
        } else {
            json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}})
        }
    }

    fn top_level_help(&self) -> Result<String, DbError> {
        let granted = self.granted_subcommands();
        let payload = json!({
            "help": "Unified DefraDB tool. Top-level commands: schema (collections/versions/views/migrations), query (fields|find|count|search|explain), mutate (preview then apply create|update|delete), p2p (status|network|pairings|enrollment). Call [\"help\", SUB] for details.",
            "granted": granted,
            "examples": {
                "schema": {"argv": ["schema", "collection", "list"]},
                "query": {"argv": ["query", "find"], "options": {"collection": "Shipment", "fields": ["reference"]}},
                "mutate": {"argv": ["mutate", "preview", "create"], "options": {"collection": "Shipment", "input": {"reference": "S1"}}},
                "p2p": {"argv": ["p2p", "status"]}
            },
            "topics": [
                ["help", "schema"],
                ["help", "query"],
                ["help", "mutate"],
                ["help", "p2p"]
            ]
        });
        serde_json::to_string(&payload).map_err(|error| DbError(error.to_string()))
    }

    fn dispatch_help(&self, args: DbParams) -> Result<String, DbError> {
        let dash_help = args
            .argv
            .iter()
            .any(|word| matches!(word.as_str(), "--help" | "-h"));
        let first = args.argv.first().map(String::as_str);

        if matches!(first, Some("--help" | "-h")) || (first == Some("help") && args.argv.len() == 1)
        {
            if !dash_help && !args.options.is_empty() {
                return Err(db_error(
                    "help accepts argv only (omit options)",
                    json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}}),
                ));
            }
            return self.top_level_help();
        }

        // Normalize `["help", domain, ...rest]` vs `[domain, "help", ...rest]` vs `[domain, ..., "--help" | "-h"]`.
        let (domain, rest, via_domain_prefix) = if first == Some("help") {
            let domain = args.argv.get(1).map(String::as_str).unwrap_or_default();
            (domain, &args.argv[2..], false)
        } else {
            (first.unwrap_or_default(), &args.argv[1..], true)
        };

        match domain {
            "schema" => {
                let mut words: Vec<String> = rest
                    .iter()
                    .filter(|word| !matches!(word.as_str(), "--help" | "-h"))
                    .cloned()
                    .collect();
                if via_domain_prefix {
                    if words.first().is_some_and(|word| word == "help") {
                        words.remove(0);
                    } else {
                        if words.get(1).is_some_and(|word| word == "preview") {
                            words.remove(1);
                        }
                        words.truncate(2);
                    }
                } else if words.get(1).is_some_and(|word| word == "preview") {
                    words.remove(1);
                }
                if !dash_help && !args.options.is_empty() {
                    let mut help_argv = vec!["help".to_owned(), "schema".to_owned()];
                    help_argv.extend(words);
                    return Err(db_error(
                        "help accepts argv only; use this call to inspect the topic",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": help_argv}}),
                    ));
                }
                crate::builtin::schema_help::help_page_for_db(&words, &self.skill_pointers)
                    .map_err(|error| DbError(error.to_string()))
            }
            "query" => {
                let mut topic: Vec<&str> = rest
                    .iter()
                    .map(String::as_str)
                    .filter(|word| !matches!(*word, "--help" | "-h"))
                    .collect();
                if via_domain_prefix && topic.first() == Some(&"help") {
                    topic.remove(0);
                }
                if !dash_help && !args.options.is_empty() {
                    let mut help_argv = vec!["help".to_owned(), "query".to_owned()];
                    help_argv.extend(topic.into_iter().map(str::to_owned));
                    return Err(db_error(
                        "help accepts argv only (omit options)",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": help_argv}}),
                    ));
                }
                if topic.len() > 1 {
                    return Err(db_error(
                        "help accepts one query command",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
                    ));
                }
                let page = query_help(topic.first().copied()).map_err(|error| {
                    db_error(
                        format!("{error:#}"),
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
                    )
                })?;
                Ok(json!({"help": page}).to_string())
            }
            "mutate" => {
                let mut topic: Vec<&str> = rest
                    .iter()
                    .map(String::as_str)
                    .filter(|word| !matches!(*word, "--help" | "-h"))
                    .collect();
                if via_domain_prefix && topic.first() == Some(&"help") {
                    topic.remove(0);
                }
                if topic.first() == Some(&"preview") && topic.len() == 2 {
                    topic.remove(0);
                }
                if !dash_help && !args.options.is_empty() {
                    let mut help_argv = vec!["help".to_owned(), "mutate".to_owned()];
                    help_argv.extend(topic.into_iter().map(str::to_owned));
                    return Err(db_error(
                        "help accepts argv only (omit options)",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": help_argv}}),
                    ));
                }
                if topic.len() > 1 {
                    return Err(db_error(
                        "help accepts [\"help\",\"mutate\"] or [\"help\",\"mutate\",COMMAND]",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "mutate"]}}),
                    ));
                }
                let page = mutate_help(topic.first().copied()).map_err(|error| {
                    db_error(
                        format!("{error:#}"),
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "mutate"]}}),
                    )
                })?;
                Ok(json!({"help": page}).to_string())
            }
            "p2p" => {
                let mut topic: Vec<&str> = rest
                    .iter()
                    .map(String::as_str)
                    .filter(|word| !matches!(*word, "--help" | "-h"))
                    .collect();
                if via_domain_prefix && topic.first() == Some(&"help") {
                    topic.remove(0);
                } else if via_domain_prefix && dash_help {
                    topic.truncate(1);
                }
                if !dash_help && !args.options.is_empty() {
                    return Err(db_error(
                        "help does not accept options",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "p2p"]}}),
                    ));
                }
                if topic.len() > 1 {
                    return Err(db_error(
                        "help accepts at most one topic",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "p2p"]}}),
                    ));
                }
                crate::builtin::p2p::help_reply(
                    topic.first().copied(),
                    self.p2p.as_ref().map(P2pTool::mutates_enabled),
                )
                .map_err(|error| DbError(error.to_string()))
            }
            topic
                if !via_domain_prefix
                    && matches!(
                        topic,
                        "collections"
                            | "fields"
                            | "relationships"
                            | "indexes"
                            | "views"
                            | "evolution"
                            | "embeddings"
                    ) =>
            {
                let mut words = vec![topic.to_owned()];
                words.extend(
                    rest.iter()
                        .filter(|word| !matches!(word.as_str(), "--help" | "-h"))
                        .cloned(),
                );
                if !dash_help && !args.options.is_empty() {
                    let mut help_argv = vec!["help".to_owned(), "schema".to_owned()];
                    help_argv.extend(words);
                    return Err(db_error(
                        "help accepts argv only; use this call to inspect the topic",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": help_argv}}),
                    ));
                }
                crate::builtin::schema_help::help_page_for_db(&words, &self.skill_pointers)
                    .map_err(|error| DbError(error.to_string()))
            }
            other => Err(db_error(
                format!(
                    "unknown db help topic {other:?}; valid top-level verbs are schema, query, mutate, p2p, help. \
                     Try {{\"argv\":[\"help\"]}} or {{\"argv\":[\"help\",\"query\"]}}"
                ),
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}}),
            )),
        }
    }
}

fn db_error(message: impl Into<String>, recovery: Value) -> DbError {
    DbError(json!({"error": message.into(), "recovery": recovery}).to_string())
}

fn extract_schema_params(
    argv: Vec<String>,
    mut options: Map<String, Value>,
) -> Result<SchemaParams, DbError> {
    let target_id = match options.remove("target_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id),
        Some(_) => {
            return Err(db_error(
                "options.target_id must be a string",
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "schema"]}}),
            ));
        }
    };
    Ok(SchemaParams {
        argv,
        target_id,
        options,
    })
}

fn extract_query_params(
    argv: Vec<String>,
    mut options: Map<String, Value>,
) -> Result<QueryParams, DbError> {
    let collection = match options.remove("collection") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(name),
        Some(_) => {
            return Err(db_error(
                "options.collection must be a string",
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
            ));
        }
    };
    Ok(QueryParams {
        argv,
        collection,
        options,
    })
}

fn suggest_domain(word: &str) -> Option<&'static str> {
    match word {
        "fields" | "find" | "count" | "search" | "explain" => Some("query"),
        "collection" | "collections" | "version" | "versions" | "view" | "views" | "migration"
        | "migrations" | "batch" => Some("schema"),
        "preview" | "create" | "update" | "delete" | "write" => Some("mutate"),
        "status" | "network" | "pairings" | "enrollment" => Some("p2p"),
        _ => None,
    }
}

impl Tool for DbTool {
    const NAME: &'static str = DB_TOOL_NAME;
    type Error = DbError;
    type Args = DbParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.into(),
            description: "Unified DefraDB tool: schema (collections/versions/views/migrations), query (fields|find|count|search|explain), mutate (preview then apply create|update|delete), p2p (status|network|pairings|enrollment). Call argv:[\"help\"] or [\"help\",SUB] for syntax.".into(),
            parameters: json!({
                "type": "object",
                "required": ["argv"],
                "additionalProperties": false,
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "description": "Command path: [\"schema\"|\"query\"|\"mutate\"|\"p2p\", ...] or [\"help\", TOPIC?]."
                    },
                    "options": {
                        "type": "object",
                        "additionalProperties": true,
                        "description": "Subcommand options (see [\"help\", SUB])."
                    }
                }
            }),
        }
    }

    fn footprint(&self, args: &Self::Args, _context: &ToolCallEnvelope) -> ToolFootprint {
        if db_is_read_footprint(&args.argv) {
            ToolFootprint::Read
        } else {
            ToolFootprint::Barrier
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        context: &ToolCallEnvelope,
    ) -> std::result::Result<String, Self::Error> {
        if args.argv.is_empty() {
            return Err(db_error(
                "db requires a command verb in argv. Valid top-level verbs: schema, query, mutate, p2p, help. \
                 Examples: {\"argv\":[\"schema\",\"collection\",\"list\"]}, \
                 {\"argv\":[\"query\",\"find\"],\"options\":{\"collection\":\"Shipment\",\"fields\":[\"reference\"]}}, \
                 {\"argv\":[\"mutate\",\"preview\",\"create\"],\"options\":{\"collection\":\"Shipment\",\"input\":{\"reference\":\"S1\"}}}, \
                 {\"argv\":[\"p2p\",\"status\"]}",
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}}),
            ));
        }

        if is_help_argv(&args.argv) {
            return self.dispatch_help(args);
        }

        let domain = args.argv[0].clone();
        let sub_argv = args.argv[1..].to_vec();

        match domain.as_str() {
            "schema" => {
                let Some(schema) = &self.schema else {
                    return Err(db_error(
                        "db schema is not granted on this agent; enable Tools.built_ins.enable_schema_tool",
                        self.grant_recovery(),
                    ));
                };
                if sub_argv.is_empty() {
                    return Err(db_error(
                        "db schema requires a subcommand (collection|version|view|migration|batch). \
                         Example: {\"argv\":[\"schema\",\"collection\",\"list\"]}",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "schema"]}}),
                    ));
                }
                let params = extract_schema_params(sub_argv, args.options)?;
                schema
                    .call_schema(params, context)
                    .await
                    .map_err(|error| DbError(error.to_string()))
            }
            "query" => {
                let Some(query) = &self.query else {
                    return Err(db_error(
                        "db query is not granted on this agent; enable Tools.datastore.enable_defra_query",
                        self.grant_recovery(),
                    ));
                };
                if sub_argv.is_empty() {
                    return Err(db_error(
                        "db query requires a verb (fields|find|count|search|explain). \
                         Example: {\"argv\":[\"query\",\"find\"],\"options\":{\"collection\":\"Shipment\",\"fields\":[\"reference\"]}}",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
                    ));
                }
                let params = extract_query_params(sub_argv, args.options)?;
                query
                    .call_query(params, context)
                    .await
                    .map_err(|error| DbError(error.to_string()))
            }
            "mutate" => {
                let Some(mutate) = &self.mutate else {
                    let collections: Vec<String> = args
                        .options
                        .get("collection")
                        .and_then(Value::as_str)
                        .map(|name| vec![name.to_owned()])
                        .unwrap_or_default();
                    return Err(db_error(
                        "db mutate is not granted on this agent; configure Tools.datastore.write_collections",
                        crate::builtin::defra_write::write_grant_guidance(
                            self.holds_tools,
                            None,
                            &collections,
                        ),
                    ));
                };
                if sub_argv.is_empty() {
                    return Err(db_error(
                        "db mutate requires a command (preview create|preview update|preview delete). \
                         Example: {\"argv\":[\"mutate\",\"preview\",\"create\"],\"options\":{\"collection\":\"Shipment\",\"input\":{\"reference\":\"S1\"}}}",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "mutate"]}}),
                    ));
                }
                let payload =
                    serde_json::to_string(&args).map_err(|error| DbError(error.to_string()))?;
                mutate
                    .call(payload, context)
                    .await
                    .map_err(|error| DbError(error.to_string()))
            }
            "p2p" => {
                let Some(p2p) = &self.p2p else {
                    return Err(db_error(
                        "db p2p is not granted on this agent; enable Tools.built_ins.enable_p2p_tool",
                        self.grant_recovery(),
                    ));
                };
                if sub_argv.is_empty() {
                    return Err(db_error(
                        "db p2p requires a command (status|network|pairings|enrollment). \
                         Example: {\"argv\":[\"p2p\",\"status\"]}",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "p2p"]}}),
                    ));
                }
                p2p.call_p2p(
                    P2pParams {
                        argv: sub_argv,
                        options: args.options,
                    },
                    context,
                )
                .await
                .map_err(|error| DbError(error.to_string()))
            }
            other => {
                let recovery = if let Some(suggested) = suggest_domain(other) {
                    let mut fixed_argv = vec![suggested.to_owned()];
                    if other == "write" {
                        fixed_argv.extend(sub_argv);
                    } else {
                        fixed_argv.extend(args.argv);
                    }
                    let mut fixed = json!({"argv": fixed_argv});
                    if !args.options.is_empty() {
                        fixed["options"] = Value::Object(args.options);
                    }
                    json!({"tool": DB_TOOL_NAME, "args": fixed})
                } else {
                    json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}})
                };
                Err(db_error(
                    format!(
                        "unknown db subcommand {other:?}; valid top-level verbs are schema, query, mutate, p2p, help. \
                         Examples: {{\"argv\":[\"schema\",\"collection\",\"list\"]}}, \
                         {{\"argv\":[\"query\",\"find\"],\"options\":{{\"collection\":\"Shipment\",\"fields\":[\"reference\"]}}}}, \
                         {{\"argv\":[\"mutate\",\"preview\",\"create\"],\"options\":{{\"collection\":\"Shipment\",\"input\":{{\"reference\":\"S1\"}}}}}}, \
                         {{\"argv\":[\"p2p\",\"status\"]}}"
                    ),
                    recovery,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests;
