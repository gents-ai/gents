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
pub enum DbError {
    #[error("{0}")]
    Refusal(String),
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Tool(#[from] gents_loop::tool::ToolError),
}

/// Canonical help text for `db mutate` (`argv: ["help", "mutate", COMMAND?]`),
/// shared by `DbTool` and `WriteTool`.
pub fn mutate_help(command: Option<&str>, has_schema: bool, holds_tools: bool) -> Result<String> {
    match command {
        None | Some("help") => {
            let mut text = String::from(
                "db mutate writes application documents within granted collections. \
                 Commands: [\"mutate\",\"preview\",\"create\"|\"update\"|\"delete\"]; apply the returned next_call.args (in script: tools.db(preview.next_call.args)) after checking its effect. \
                 Call [\"help\",\"mutate\",\"create\"|\"update\"|\"delete\"] for syntax.",
            );
            if holds_tools {
                text.push_str(" Configuration uses config.");
            }
            if has_schema {
                text.push_str(" Definitions use db schema.");
            }
            Ok(text)
        }
        Some("create") => Ok(
            "Preview with {argv:[\"mutate\",\"preview\",\"create\"],options:{collection:\"Shipment\",input:{reference:\"S1\",status:\"queued\"}}}. \
             Inspect effect and apply next_call.args (in script: tools.db(preview.next_call.args)). Input fields must exist in the native schema. Empty nillable lists become null; JSON scalar arrays remain JSON."
                .to_owned(),
        ),
        Some("update") => Ok(
            "Preview with {argv:[\"mutate\",\"preview\",\"update\"],options:{collection:\"Shipment\",filter:{reference:{_eq:\"S1\"}},max_targets:1,input:{status:\"delivered\"}}}. \
             A nonempty filter and max_targets 1–100 are required. Inspect targets, then apply next_call.args (in script: tools.db(preview.next_call.args)). Its digest binds input, schema and observed document versions; changed state requires a fresh preview."
                .to_owned(),
        ),
        Some("delete") => Ok(
            "Preview with {argv:[\"mutate\",\"preview\",\"delete\"],options:{collection:\"Shipment\",filter:{reference:{_eq:\"S1\"}},max_targets:1}}. \
             A nonempty filter and max_targets 1–100 are required. Inspect targets, then apply next_call.args (in script: tools.db(preview.next_call.args)). Zero matches or too many matches are refused. Changed state requires a fresh preview."
                .to_owned(),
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
    tenant_bounded: bool,
    caller: Option<(gents_store::config_client::ConfigAccess, String, String)>,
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

    pub fn with_tenant_bounded(mut self, bounded: bool) -> Self {
        self.tenant_bounded = bounded;
        self
    }

    pub fn with_caller(
        mut self,
        access: gents_store::config_client::ConfigAccess,
        node_did: impl Into<String>,
        agent_did: impl Into<String>,
    ) -> Self {
        self.caller = Some((access, node_did.into(), agent_did.into()));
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

    pub fn advertised_verbs(&self) -> Vec<&'static str> {
        let mut verbs = self.granted_subcommands();
        verbs.push("help");
        verbs
    }

    fn domain_summary(&self, domain: &str) -> Option<&'static str> {
        Some(match domain {
            "schema" => "schema (collections/versions/views/migrations)",
            "query" => "query (fields|find|count|search|explain)",
            "mutate" => "mutate (preview then apply create|update|delete)",
            "p2p" => {
                if self.p2p.as_ref().is_some_and(P2pTool::mutates_enabled) {
                    "p2p (status|network|pairings|enrollment)"
                } else {
                    "p2p (status|network|pairings|enrollment reads)"
                }
            }
            _ => return None,
        })
    }

    fn domain_example(domain: &str) -> Option<Value> {
        Some(match domain {
            "schema" => json!({"argv": ["schema", "collection", "list"]}),
            "query" => {
                json!({"argv": ["query", "find"], "options": {"collection": "Shipment", "fields": ["reference"]}})
            }
            "mutate" => {
                json!({"argv": ["mutate", "preview", "create"], "options": {"collection": "Shipment", "input": {"reference": "S1"}}})
            }
            "p2p" => json!({"argv": ["p2p", "status"]}),
            _ => return None,
        })
    }

    fn advertised_examples(&self) -> Map<String, Value> {
        self.advertised_verbs()
            .into_iter()
            .filter_map(|verb| Self::domain_example(verb).map(|ex| (verb.to_owned(), ex)))
            .collect()
    }

    fn examples_clause(&self) -> String {
        let examples = self.advertised_examples();
        if examples.is_empty() {
            return r#"Example: {"argv":["help"]}"#.to_owned();
        }
        let rendered = examples
            .values()
            .map(|ex| ex.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!("Examples: {rendered}")
    }

    fn ungranted_domain_message(&self, domain: &str, field: &str) -> String {
        if self.tenant_bounded && matches!(domain, "schema" | "p2p") {
            if domain == "schema" && self.query.is_some() {
                return "db schema (DDL) is not available under tenant bounds; use db query fields to inspect installed collection schemas and fields".to_owned();
            }
            return format!("db {domain} is not available under tenant bounds");
        }
        if domain == "mutate" {
            return if self.holds_tools {
                format!(
                    "db {domain} is not granted on this agent; {field} is operator-managed and cannot be self-widened to collections this agent does not already hold (for scoped query/create/upsert/update tools without write_collections, create a DatastoreToolSurface with config [\"datastore\",\"create\"] and attach its ID to Tools.datastore.datastore_tool_surface_ids, or ask an operator or an agent that already holds the collection)"
                )
            } else {
                format!(
                    "db {domain} is not granted on this agent; {field} is operator-managed and cannot be self-widened to collections this agent does not already hold (ask an operator or Engineer to configure a DatastoreToolSurface for scoped query/create/upsert/update tools, or to grant {field})"
                )
            };
        }
        if self.holds_tools {
            format!(
                "db {domain} is not granted on this agent; enable {field}. After editing your own Tools, check the receipt; if applied, exit `script` and call the tool again without ending your reply"
            )
        } else {
            let label = match domain {
                "schema" => "schema management",
                "query" => "datastore query",
                "p2p" => "peer/P2P operations",
                other => other,
            };
            format!(
                "db {domain} is not granted on this agent; ask an operator or Engineer to enable {label} on your agent tools (you do not hold config tools access)"
            )
        }
    }

    fn grant_recovery_for(&self, domain: &str) -> Value {
        if domain == "mutate" {
            return json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "mutate"]}});
        }
        if self.tenant_bounded && matches!(domain, "schema" | "p2p") {
            if domain == "schema" && self.query.is_some() {
                return json!({"tool": DB_TOOL_NAME, "args": {"argv": ["query", "fields"]}});
            }
            return json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}});
        }
        if domain == "schema" && !self.holds_tools && self.query.is_some() {
            return json!({"tool": DB_TOOL_NAME, "args": {"argv": ["query", "fields"]}});
        }
        self.grant_recovery()
    }

    fn grant_recovery(&self) -> Value {
        if self.holds_tools {
            json!({"tool": "config", "args": {"argv": ["help", "tools"]}})
        } else {
            json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}})
        }
    }

    fn top_level_help(&self) -> Result<String, DbError> {
        let advertised = self.advertised_verbs();
        let granted: Vec<&'static str> = advertised
            .into_iter()
            .filter(|verb| *verb != "help")
            .collect();
        let summaries: Vec<&'static str> = granted
            .iter()
            .filter_map(|domain| self.domain_summary(domain))
            .collect();
        let help_text = if summaries.is_empty() {
            "Unified DefraDB tool. No db subcommands are currently granted on this agent."
                .to_owned()
        } else {
            format!(
                "Unified DefraDB tool. Top-level commands: {}. Call [\"help\", SUB] for details.",
                summaries.join(", ")
            )
        };
        let topics: Vec<Value> = granted
            .iter()
            .map(|domain| json!(["help", domain]))
            .collect();
        let payload = json!({
            "help": help_text,
            "granted": granted,
            "examples": Value::Object(self.advertised_examples()),
            "topics": topics
        });
        serde_json::to_string(&payload).map_err(|error| DbError::Refusal(error.to_string()))
    }

    fn dispatch_query_help(
        &self,
        preset_topic: Option<&str>,
        rest: &[String],
        via_domain_prefix: bool,
        dash_help: bool,
        options: &Map<String, Value>,
    ) -> Result<String, DbError> {
        if self.query.is_none() {
            return Err(db_error(
                self.ungranted_domain_message("query", "Tools.datastore.enable_defra_query"),
                self.grant_recovery(),
            ));
        }
        let mut topic: Vec<&str> = preset_topic.into_iter().collect();
        let mut extra: Vec<&str> = rest
            .iter()
            .map(String::as_str)
            .filter(|word| !matches!(*word, "--help" | "-h"))
            .collect();
        if via_domain_prefix && extra.first() == Some(&"help") {
            extra.remove(0);
        }
        topic.extend(extra);
        if !dash_help && !options.is_empty() {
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
        let page = query_help(
            topic.first().copied(),
            self.schema.is_some(),
            self.holds_tools,
        )
        .map_err(|error| {
            db_error(
                format!("{error:#}"),
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
            )
        })?;
        Ok(json!({"help": page}).to_string())
    }

    fn dispatch_mutate_help(
        &self,
        topic: Vec<&str>,
        dash_help: bool,
        options: &Map<String, Value>,
    ) -> Result<String, DbError> {
        if !dash_help && !options.is_empty() {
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
        let page = mutate_help(
            topic.first().copied(),
            self.schema.is_some(),
            self.holds_tools,
        )
        .map_err(|error| {
            db_error(
                format!("{error:#}"),
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "mutate"]}}),
            )
        })?;
        let mut payload = json!({"help": page});
        if self.mutate.is_none() {
            payload["granted"] = json!(false);
            payload["grant_guidance"] =
                json!(self.ungranted_domain_message("mutate", "Tools.datastore.write_collections"));
        }
        Ok(payload.to_string())
    }

    fn dispatch_p2p_help(
        &self,
        topic: Vec<&str>,
        dash_help: bool,
        options: &Map<String, Value>,
    ) -> Result<String, DbError> {
        if !dash_help && !options.is_empty() {
            let mut help_argv = vec!["help".to_owned(), "p2p".to_owned()];
            help_argv.extend(topic.into_iter().map(str::to_owned));
            return Err(db_error(
                "help does not accept options",
                json!({"tool": DB_TOOL_NAME, "args": {"argv": help_argv}}),
            ));
        }
        if topic.len() > 1 {
            return Err(db_error(
                "help accepts at most one topic",
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "p2p"]}}),
            ));
        }
        let mutates = self.p2p.as_ref().is_some_and(P2pTool::mutates_enabled);
        let reply = crate::builtin::p2p::help_reply(topic.first().copied(), mutates)
            .map_err(|error| DbError::Refusal(error.to_string()))?;
        if self.p2p.is_none() {
            let mut payload: Value = serde_json::from_str(&reply)
                .map_err(|error| DbError::Refusal(error.to_string()))?;
            payload["granted"] = json!(false);
            payload["grant_guidance"] =
                json!(self.ungranted_domain_message("p2p", "Tools.built_ins.enable_p2p_tool"));
            return serde_json::to_string(&payload)
                .map_err(|error| DbError::Refusal(error.to_string()));
        }
        Ok(reply)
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
                if self.schema.is_none() {
                    return Err(db_error(
                        self.ungranted_domain_message(
                            "schema",
                            "Tools.built_ins.enable_schema_tool",
                        ),
                        self.grant_recovery_for("schema"),
                    ));
                }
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
                    .map_err(|error| DbError::Refusal(error.to_string()))
            }
            "query" => {
                self.dispatch_query_help(None, rest, via_domain_prefix, dash_help, &args.options)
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
                self.dispatch_mutate_help(topic, dash_help, &args.options)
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
                self.dispatch_p2p_help(topic, dash_help, &args.options)
            }
            topic if !via_domain_prefix && matches!(topic, "create" | "update" | "delete") => {
                let mut words = vec![topic];
                words.extend(
                    rest.iter()
                        .map(String::as_str)
                        .filter(|word| !matches!(*word, "--help" | "-h")),
                );
                self.dispatch_mutate_help(words, dash_help, &args.options)
            }
            "scope" if !via_domain_prefix => {
                let mut words = vec!["scope"];
                words.extend(
                    rest.iter()
                        .map(String::as_str)
                        .filter(|word| !matches!(*word, "--help" | "-h")),
                );
                self.dispatch_p2p_help(words, dash_help, &args.options)
            }
            topic
                if QUERY_VERBS.contains(&topic)
                    && (topic != "fields"
                        || via_domain_prefix
                        || (self.schema.is_none() && rest.is_empty())) =>
            {
                self.dispatch_query_help(
                    Some(topic),
                    rest,
                    via_domain_prefix,
                    dash_help,
                    &args.options,
                )
            }
            topic
                if !via_domain_prefix
                    && matches!(
                        topic,
                        "collection"
                            | "collections"
                            | "fields"
                            | "relationships"
                            | "indexes"
                            | "view"
                            | "views"
                            | "version"
                            | "versions"
                            | "migration"
                            | "migrations"
                            | "lens"
                            | "lenses"
                            | "batch"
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
                if self.schema.is_none() {
                    return Err(db_error(
                        self.ungranted_domain_message(
                            "schema",
                            "Tools.built_ins.enable_schema_tool",
                        ),
                        self.grant_recovery_for("schema"),
                    ));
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
                    .map_err(|error| DbError::Refusal(error.to_string()))
            }
            other => {
                let verbs = self.advertised_verbs().join(", ");
                let follow_up = self
                    .granted_subcommands()
                    .first()
                    .map(|domain| format!(" or {{\"argv\":[\"help\",{domain:?}]}}"))
                    .unwrap_or_default();
                Err(db_error(
                    format!(
                        "unknown db help topic {other:?}; valid top-level verbs are {verbs}. Try {{\"argv\":[\"help\"]}}{follow_up}"
                    ),
                    json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}}),
                ))
            }
        }
    }
}

fn db_error(message: impl Into<String>, recovery: Value) -> DbError {
    DbError::Refusal(json!({"error": message.into(), "recovery": recovery}).to_string())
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

fn is_readonly_p2p_argv(argv: &[String]) -> bool {
    match argv.first().map(String::as_str) {
        Some("status" | "network") => true,
        Some("pairings") => matches!(
            argv.get(1).map(String::as_str),
            None | Some("list" | "get" | "preview")
        ),
        Some("enrollment") => matches!(
            argv.get(1).map(String::as_str),
            None | Some("pending" | "history")
        ),
        _ => false,
    }
}

const QUERY_VERBS: [&str; 5] = ["fields", "find", "count", "search", "explain"];

fn classify_bare_domain(argv: &[String]) -> Option<(&'static str, &'static str)> {
    let first = argv.first().map(String::as_str)?;
    Some(match first {
        verb if QUERY_VERBS.contains(&verb) => ("query", "Tools.datastore.enable_defra_query"),
        "collection" | "collections" | "version" | "versions" | "view" | "views" | "migration"
        | "migrations" | "batch" => ("schema", "Tools.built_ins.enable_schema_tool"),
        "preview" | "create" | "update" | "delete" | "write" => {
            ("mutate", "Tools.datastore.write_collections")
        }
        "status" | "network" | "pairings" | "enrollment" => {
            ("p2p", "Tools.built_ins.enable_p2p_tool")
        }
        _ => return None,
    })
}

fn suggest_domain_args(
    argv: &[String],
    options: &Map<String, Value>,
    granted: &[&str],
    p2p_mutates: bool,
) -> Option<Value> {
    let (candidate, _) = classify_bare_domain(argv)?;
    if !granted.contains(&candidate) {
        return None;
    }
    if candidate == "p2p" && !p2p_mutates && !is_readonly_p2p_argv(argv) {
        return None;
    }
    if candidate == "schema" {
        let params = extract_schema_params(argv.to_vec(), options.clone()).ok()?;
        return Some(crate::builtin::schema_help::suggest_db_args(params));
    }
    let first = argv.first().map(String::as_str)?;
    let mut fixed = vec![candidate.to_owned()];
    if candidate == "mutate" && first == "write" {
        fixed.extend(argv.iter().skip(1).cloned());
    } else {
        fixed.extend(argv.iter().cloned());
    }
    let mut args = json!({"argv": fixed});
    if !options.is_empty() {
        args["options"] = Value::Object(options.clone());
    }
    Some(args)
}

impl Tool for DbTool {
    const NAME: &'static str = DB_TOOL_NAME;
    type Error = DbError;
    type Args = DbParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let advertised = self.advertised_verbs();
        let summaries: Vec<&'static str> = advertised
            .iter()
            .filter_map(|verb| self.domain_summary(verb))
            .collect();
        let argv_choices: Vec<String> = advertised
            .iter()
            .filter(|verb| **verb != "help")
            .map(|verb| format!("{verb:?}"))
            .collect();
        let description = if summaries.is_empty() {
            "Unified DefraDB tool. Call argv:[\"help\"] for syntax.".to_owned()
        } else {
            format!(
                "Unified DefraDB tool: {}. Call argv:[\"help\"] or [\"help\",SUB] for syntax.",
                summaries.join(", ")
            )
        };
        let argv_desc = if argv_choices.is_empty() {
            r#"Command path: ["help"]."#.to_owned()
        } else {
            format!(
                "Command path: [{}, ...] or [\"help\", TOPIC?].",
                argv_choices.join("|")
            )
        };
        ToolDefinition {
            name: Self::NAME.into(),
            description,
            parameters: json!({
                "type": "object",
                "required": ["argv"],
                "additionalProperties": false,
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "description": argv_desc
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
            let verbs = self.advertised_verbs().join(", ");
            let examples = self.examples_clause();
            return Err(db_error(
                format!(
                    "db requires a command verb in argv. Valid top-level verbs: {verbs}. {examples}"
                ),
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
                        self.ungranted_domain_message(
                            "schema",
                            "Tools.built_ins.enable_schema_tool",
                        ),
                        self.grant_recovery_for("schema"),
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
                schema.call_schema(params, context).await.map_err(|error| {
                    if error.is_store_unavailable() {
                        DbError::Unavailable(error.to_string())
                    } else {
                        DbError::Refusal(error.to_string())
                    }
                })
            }
            "query" => {
                let Some(query) = &self.query else {
                    return Err(db_error(
                        self.ungranted_domain_message(
                            "query",
                            "Tools.datastore.enable_defra_query",
                        ),
                        self.grant_recovery(),
                    ));
                };
                if sub_argv.is_empty() {
                    return Err(db_error(
                        "db query requires a verb (fields|find|count|search|explain) and options.collection (never in argv). \
                         Example: {\"argv\":[\"query\",\"find\"],\"options\":{\"collection\":\"Shipment\",\"fields\":[\"reference\"]}}",
                        json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
                    ));
                }
                let params = extract_query_params(sub_argv, args.options)?;
                query.call_query(params, context).await.map_err(|error| {
                    if error.is_store_unavailable() {
                        DbError::Unavailable(error.to_string())
                    } else {
                        DbError::Refusal(error.to_string())
                    }
                })
            }
            "mutate" => {
                let Some(mutate) = &self.mutate else {
                    let collections: Vec<String> = args
                        .options
                        .get("collection")
                        .and_then(Value::as_str)
                        .map(|name| vec![name.to_owned()])
                        .unwrap_or_default();
                    let datastore = match &self.caller {
                        Some((access, node_did, agent_did)) => {
                            crate::builtin::defra_write::load_caller_datastore(
                                access, node_did, agent_did,
                            )
                            .await
                        }
                        None => None,
                    };
                    return Err(db_error(
                        self.ungranted_domain_message(
                            "mutate",
                            "Tools.datastore.write_collections",
                        ),
                        crate::builtin::defra_write::write_grant_guidance(
                            datastore.as_ref(),
                            &collections,
                            false,
                            self.holds_tools,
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
                let payload = serde_json::to_string(&args)
                    .map_err(|error| DbError::Refusal(error.to_string()))?;
                mutate.call(payload, context).await.map_err(DbError::Tool)
            }
            "p2p" => {
                let Some(p2p) = &self.p2p else {
                    return Err(db_error(
                        self.ungranted_domain_message("p2p", "Tools.built_ins.enable_p2p_tool"),
                        self.grant_recovery_for("p2p"),
                    ));
                };
                if sub_argv.is_empty() {
                    let cmds = if p2p.mutates_enabled() {
                        "status|network|pairings|enrollment"
                    } else {
                        "status|network|pairings list/get|enrollment pending/history"
                    };
                    return Err(db_error(
                        format!(
                            "db p2p requires a command ({cmds}). Example: {{\"argv\":[\"p2p\",\"status\"]}}"
                        ),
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
                .map_err(|error| {
                    if error.is_store_unavailable() {
                        DbError::Unavailable(error.to_string())
                    } else {
                        DbError::Refusal(error.to_string())
                    }
                })
            }
            other => {
                let granted = self.granted_subcommands();
                if let Some((target_domain, grant_field)) = classify_bare_domain(&args.argv) {
                    if !granted.contains(&target_domain) {
                        return Err(db_error(
                            self.ungranted_domain_message(target_domain, grant_field),
                            self.grant_recovery_for(target_domain),
                        ));
                    }
                }
                let p2p_mutates = self.p2p.as_ref().is_some_and(P2pTool::mutates_enabled);
                let recovery = if let Some(fixed_args) =
                    suggest_domain_args(&args.argv, &args.options, &granted, p2p_mutates)
                {
                    json!({"tool": DB_TOOL_NAME, "args": fixed_args})
                } else {
                    json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help"]}})
                };
                let verbs = self.advertised_verbs().join(", ");
                let examples = self.examples_clause();
                Err(db_error(
                    format!(
                        "unknown db subcommand {other:?}; valid top-level verbs are {verbs}. {examples}"
                    ),
                    recovery,
                ))
            }
        }
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        match error {
            DbError::Refusal(text) => gents_loop::tool::ToolError::ReportedFailure {
                class: gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError,
                text,
            },
            DbError::Unavailable(text) => gents_loop::tool::ToolError::ReportedFailure {
                class: gents_loop::tool_call_lifecycle::FailureClass::ServiceUnavailable,
                text,
            },
            DbError::Tool(tool_error) => tool_error,
        }
    }
}

#[cfg(test)]
mod tests;
