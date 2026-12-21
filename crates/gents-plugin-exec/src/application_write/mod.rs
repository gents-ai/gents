use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

use gents_loop::tool::{Tool, ToolDefinition};
use gents_protocol::tool_names::DB_TOOL_NAME;
use gents_session::defra_tools::defra_query::{CollectionScope, DefraQueryParams};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};

mod plugin_writes;
pub use plugin_writes::{apply_plugin_writes_in_txn, apply_signed_plugin_writes_in_txn};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriteParams {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
pub struct Observation {
    pub operation: String,
    pub granted: bool,
    pub application: bool,
    pub protected: bool,
    pub credential: bool,
    pub bounded: bool,
    pub targets: usize,
    pub limit: usize,
    pub preview: bool,
    pub digest_matches: bool,
}
impl Observation {
    pub(crate) fn admitted(&self) -> bool {
        self.granted
            && self.application
            && !self.protected
            && !self.credential
            && self.bounded
            && self.limit > 0
            && self.limit <= 100
            && self.targets <= self.limit
            && (self.operation == "create" || self.targets > 0)
    }
    pub(crate) fn may_apply(&self) -> bool {
        self.admitted() && !self.preview && self.digest_matches
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WriteError(String);

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct WriteRecovery {
    message: String,
    recovery: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum WriteFailure {
    #[error(transparent)]
    Recovery(#[from] WriteRecovery),
    #[error(fmt = gents_protocol::error_chain::held)]
    Access(#[from] gents_store::config_client::ConfigClientError),
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

impl WriteFailure {
    /// A transparent variant hides the error it wraps from `source()`, so the
    /// erased form is the wrapped error itself.
    fn erased(self) -> anyhow::Error {
        match self {
            Self::Recovery(error) => error.into(),
            Self::Access(error) => error.into(),
            Self::Other(error) => error,
        }
    }
}

impl gents_store::config_client::TransactionFailure for WriteFailure {
    fn config_client_error(&self) -> Option<&gents_store::config_client::ConfigClientError> {
        match self {
            Self::Access(error) => Some(error),
            Self::Other(error) => {
                gents_store::config_client::TransactionFailure::config_client_error(error)
            }
            Self::Recovery(_) => None,
        }
    }

    fn rerun_requested(&self) -> Option<&gents_store::config_client::RerunNote> {
        match self {
            Self::Access(error) => {
                gents_store::config_client::TransactionFailure::rerun_requested(error)
            }
            Self::Other(error) => {
                gents_store::config_client::TransactionFailure::rerun_requested(error)
            }
            Self::Recovery(_) => None,
        }
    }
}

/// Encode `WriteParams` as arguments to the unified `db` tool (`argv: ["mutate", ...]`).
pub fn db_mutate_args(args: &WriteParams) -> Value {
    if args.argv.first().is_some_and(|word| word == "help") {
        let mut argv = vec!["help".to_owned(), "mutate".to_owned()];
        argv.extend(args.argv.iter().skip(1).cloned());
        return json!({"argv": argv});
    }
    let mut argv = Vec::with_capacity(args.argv.len() + 1);
    if args.argv.first().map(String::as_str) != Some("mutate") {
        argv.push("mutate".to_owned());
    }
    argv.extend(args.argv.iter().cloned());
    let mut options = args.options.clone();
    if let Some(collection) = &args.collection {
        options.insert("collection".to_owned(), Value::String(collection.clone()));
    }
    if options.is_empty() {
        json!({"argv": argv})
    } else {
        json!({"argv": argv, "options": options})
    }
}

fn normalize_write_params(raw: &WriteParams) -> std::result::Result<WriteParams, WriteFailure> {
    let mut args = raw.clone();
    if args.argv.first().is_some_and(|word| word == "mutate") {
        args.argv.remove(0);
    }
    if args.collection.is_none() {
        if let Some(value) = args.options.remove("collection") {
            match value {
                Value::Null => {}
                Value::String(name) => args.collection = Some(name),
                _ => {
                    return Err(anyhow!("options.collection must be a string").into());
                }
            }
        }
    }
    Ok(args)
}

fn recovery(message: impl Into<String>, tool: &str, args: Value) -> WriteFailure {
    WriteRecovery {
        message: message.into(),
        recovery: json!({"tool":tool,"args":args}),
    }
    .into()
}
fn preview_call(args: &WriteParams) -> WriteParams {
    let mut next = args.clone();
    next.options.remove("digest");
    if next.argv.first().is_none_or(|v| v != "preview") {
        next.argv.insert(0, "preview".into());
    }
    next
}

fn parse_write_operation<'a>(
    args: &'a WriteParams,
    words: &[&'a str],
    preview: bool,
) -> std::result::Result<&'a str, WriteFailure> {
    match words {
        ["preview", op @ ("create" | "update" | "delete")] if preview => Ok(*op),
        [op @ ("create" | "update" | "delete")] => Ok(*op),
        ["preview", op @ ("create" | "update" | "delete"), col] if args.collection.is_none() => {
            let mut corrected = args.clone();
            corrected.argv = vec!["preview".into(), (*op).into()];
            corrected.collection = Some((*col).into());
            Err(recovery(
                format!(
                    "argv takes only [\"mutate\", \"preview\", {op:?}]; pass {col:?} in options.collection instead"
                ),
                DB_TOOL_NAME,
                db_mutate_args(&corrected),
            ))
        }
        [op @ ("create" | "update" | "delete"), col] if args.collection.is_none() => {
            let mut corrected = args.clone();
            corrected.argv = vec![(*op).into()];
            corrected.collection = Some((*col).into());
            let next = if corrected.options.contains_key("digest") {
                corrected
            } else {
                preview_call(&corrected)
            };
            Err(recovery(
                format!(
                    "argv takes only [\"mutate\", {op:?}] (or [\"mutate\", \"preview\", {op:?}]); pass {col:?} in options.collection instead"
                ),
                DB_TOOL_NAME,
                db_mutate_args(&next),
            ))
        }
        _ => Err(anyhow!(
            "unknown mutate command; call db with {{\"argv\":[\"help\",\"mutate\"]}}"
        )
        .into()),
    }
}

fn next_for_corrected_options(corrected: &WriteParams, preview: bool) -> Value {
    let next = if preview || corrected.options.contains_key("digest") {
        corrected.clone()
    } else {
        preview_call(corrected)
    };
    db_mutate_args(&next)
}

fn unknown_write_option(
    args: &WriteParams,
    operation: &str,
    preview: bool,
    key: &str,
    allowed: &[&str],
) -> WriteFailure {
    if matches!(key, "fields" | "doc" | "values" | "value" | "data")
        && matches!(operation, "create" | "update")
    {
        let next_args = if !args.options.contains_key("input") {
            let mut corrected = args.clone();
            if let Some(val) = corrected.options.remove(key) {
                corrected.options.insert("input".into(), val);
            }
            next_for_corrected_options(&corrected, preview)
        } else {
            json!({"argv":["help","mutate",operation]})
        };
        return recovery(
            format!(
                "unknown option {key:?}; use options.input (not {key:?}) for document fields. Accepted options: {allowed:?}"
            ),
            DB_TOOL_NAME,
            next_args,
        );
    }
    if matches!(key, "doc_id" | "id") && matches!(operation, "update" | "delete") {
        let next_args = if !args.options.contains_key("filter") {
            if let Some(id_val) = args.options.get(key).filter(|v| v.as_str().is_some()) {
                let mut corrected = args.clone();
                corrected.options.remove(key);
                corrected
                    .options
                    .insert("filter".into(), json!({"_docID": {"_eq": id_val}}));
                corrected
                    .options
                    .entry("max_targets")
                    .or_insert_with(|| json!(1));
                next_for_corrected_options(&corrected, preview)
            } else {
                json!({"argv":["help","mutate",operation]})
            }
        } else {
            json!({"argv":["help","mutate",operation]})
        };
        return recovery(
            format!(
                "unknown option {key:?}; {operation} selects records by options.filter (for example {{\"_docID\":{{\"_eq\":\"bae-...\"}}}}) and options.max_targets (1–100). Accepted options: {allowed:?}"
            ),
            DB_TOOL_NAME,
            next_args,
        );
    }
    if key == "input" && operation == "delete" {
        let mut next_args = json!({"argv":["help","mutate","delete"]});
        if !args.options.contains_key("filter") {
            if let Some(input_obj) = args.options.get("input").and_then(Value::as_object) {
                if !input_obj.is_empty() {
                    let mut filter = Map::new();
                    for (field, val) in input_obj {
                        if val.is_object() {
                            filter.insert(field.clone(), val.clone());
                        } else {
                            filter.insert(field.clone(), json!({"_eq": val}));
                        }
                    }
                    let mut corrected = args.clone();
                    corrected.options.remove("input");
                    corrected
                        .options
                        .insert("filter".into(), Value::Object(filter));
                    corrected
                        .options
                        .entry("max_targets")
                        .or_insert_with(|| json!(1));
                    next_args = next_for_corrected_options(&corrected, preview);
                }
            }
        }
        return recovery(
            format!(
                "unknown option \"input\"; delete takes options.filter and options.max_targets (not \"input\"). Accepted options: {allowed:?}"
            ),
            DB_TOOL_NAME,
            next_args,
        );
    }
    anyhow!("unknown option {key:?}; accepted options: {allowed:?}").into()
}

#[derive(Clone)]
struct WritePlan<'a> {
    operation: &'a str,
    preview: bool,
    collection: &'a str,
    limit: usize,
    filter: Option<Value>,
    input: Option<Map<String, Value>>,
}

#[derive(Clone)]
pub struct WriteTool {
    access: ConfigAccess,
    collections: BTreeSet<String>,
    actor: Option<identity::Did>,
    capabilities: gents_tools::plugin_host::DbWriteCapabilities,
}
impl WriteTool {
    pub fn new(
        access: ConfigAccess,
        collections: BTreeSet<String>,
        actor: Option<identity::Did>,
    ) -> Self {
        Self {
            access,
            collections,
            actor,
            capabilities: gents_tools::plugin_host::DbWriteCapabilities::default(),
        }
    }

    pub fn with_capabilities(
        mut self,
        capabilities: gents_tools::plugin_host::DbWriteCapabilities,
    ) -> Self {
        self.capabilities = capabilities;
        self
    }
    pub async fn execute(&self, args: &WriteParams) -> Result<Value> {
        self.run(args).await.map_err(WriteFailure::erased)
    }

    async fn run(&self, raw_args: &WriteParams) -> std::result::Result<Value, WriteFailure> {
        let args = normalize_write_params(raw_args)?;
        let args = &args;
        if args.argv.first().is_some_and(|v| v == "help")
            || args.argv.last().is_some_and(|v| v == "--help")
        {
            let dash_help = args.argv.last().is_some_and(|v| v == "--help");
            if !dash_help && !args.options.is_empty() {
                return Err(recovery(
                    "help accepts argv only (omit options)",
                    DB_TOOL_NAME,
                    db_mutate_args(args),
                ));
            }
            let words: Vec<_> = args.argv.iter().map(String::as_str).collect();
            let command = match words.as_slice() {
                ["help"] => None,
                ["help", command] | [command, "--help"] | ["preview", command, "--help"] => {
                    Some(*command)
                }
                _ => {
                    return Err(
                        anyhow!("help accepts [help,mutate] or [help,mutate,command]").into(),
                    );
                }
            };
            let help = gents_tools::builtin::db::mutate_help(
                command,
                self.capabilities.has_schema,
                self.capabilities.holds_tools,
            )?;
            return Ok(json!({"help":help}));
        }
        let preview = args.argv.first().is_some_and(|v| v == "preview");
        let words: Vec<_> = args.argv.iter().map(String::as_str).collect();
        let operation = parse_write_operation(args, &words, preview)?;
        let collection = args.collection.as_deref().ok_or_else(|| {
            let can_query_writable = (self.collections.is_empty()
                && self.capabilities.has_any_query())
                || self
                    .collections
                    .iter()
                    .any(|c| self.capabilities.allows_query(c));
            let hint = if can_query_writable {
                "options.collection is required; discover fields with db argv:[\"query\",\"fields\"]"
                    .to_owned()
            } else if self.capabilities.has_schema {
                "options.collection is required; list collections with db argv:[\"schema\",\"collection\",\"list\"]"
                    .to_owned()
            } else {
                format!(
                    "options.collection is required; granted write collections: {:?}",
                    self.collections
                )
            };
            anyhow!(hint)
        })?;
        gents_store::graphql::validate_collection_identifier(collection)
            .map_err(anyhow::Error::from)?;
        let managed = gents_store::schema::catalog::is_runtime_collection(collection);
        let protected = gents_documents::PROTECTED_DATASTORE_COLLECTIONS.contains(&collection);
        let credential = gents_protocol::schemas::is_credential_collection(collection);
        if protected {
            return Err(anyhow!("{collection} is protected and cannot be mutated").into());
        }
        if credential {
            return Err(recovery(
                format!("{collection} contains credentials; use its credential/config owner"),
                "config",
                json!({"argv":["help"]}),
            ));
        }
        if managed {
            return Err(recovery(
                format!("{collection} is Gents-managed; use config or its runtime owner"),
                "config",
                json!({"argv":["help"]}),
            ));
        }
        if !self.collections.contains(collection) {
            return Err(recovery(
                format!(
                    "collection {collection:?} is outside the exact write grant {:?}; datastore.write_collections is operator-managed and cannot be self-widened, so use only your granted collections or ask an operator/Engineer",
                    self.collections
                ),
                DB_TOOL_NAME,
                json!({"argv": ["help", "mutate"]}),
            ));
        }
        let allowed: &[&str] = match operation {
            "create" => &["input", "digest"],
            "update" => &["input", "filter", "max_targets", "digest"],
            "delete" => &["filter", "max_targets", "digest"],
            _ => unreachable!(),
        };
        for key in args.options.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(unknown_write_option(args, operation, preview, key, allowed));
            }
        }
        let limit = if operation == "create" {
            1
        } else {
            args.options
                .get("max_targets")
                .and_then(Value::as_u64)
                .context("max_targets is required and must be 1–100")? as usize
        };
        if !(limit > 0 && limit <= 100) {
            return Err(anyhow!("max_targets must be 1–100").into());
        }
        let filter = if operation == "create" {
            None
        } else {
            let missing_filter = if self.capabilities.allows_query(collection) {
                "update/delete require a nonempty filter object; use db query find to choose exact targets"
            } else {
                "update/delete require a nonempty filter object"
            };
            Some(
                args.options
                    .get("filter")
                    .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
                    .context(missing_filter)?
                    .clone(),
            )
        };
        let input = if operation == "delete" {
            None
        } else {
            let missing_input = if self.capabilities.allows_query(collection) {
                "options.input must be a nonempty object; discover fields with db query fields"
            } else if self.capabilities.has_schema {
                "options.input must be a nonempty object; inspect fields with db schema collection get"
            } else {
                "options.input must be a nonempty object of field values for this collection"
            };
            Some(
                args.options
                    .get("input")
                    .and_then(Value::as_object)
                    .filter(|v| !v.is_empty())
                    .context(missing_input)?
                    .clone(),
            )
        };
        if preview && args.options.contains_key("digest") {
            return Err(anyhow!("preview returns a digest; omit digest while previewing").into());
        }
        let plan = WritePlan {
            operation,
            preview,
            collection,
            limit,
            filter,
            input,
        };
        if let Some(actor) = &self.actor {
            if self.access.actor_did().as_deref() != Some(actor.as_str()) {
                return Err(anyhow!("application write actor mismatch").into());
            }
        }
        if preview {
            self.access
                .transact_readonly("application_write", |txn| {
                    Box::pin(self.in_transaction(txn, args, plan.clone()))
                })
                .await
        } else {
            let result = self
                .access
                .transact_write("application_write", |txn| {
                    Box::pin(self.in_transaction(txn, args, plan.clone()))
                })
                .await;
            match result {
                Ok(value) => Ok(value),
                Err(error) => {
                    let deleted_id = match &error {
                        WriteFailure::Recovery(_) => None,
                        WriteFailure::Access(err) => {
                            gents_store::config_client::deleted_document_id_in(err)
                                .map(str::to_owned)
                        }
                        WriteFailure::Other(err) => {
                            gents_store::config_client::deleted_document_id_in(err.as_ref())
                                .map(str::to_owned)
                        }
                    };
                    if let Some(doc_id) = deleted_id {
                        Err(recovery(
                            format!(
                                "cannot recreate deleted document {doc_id} in {collection}: DefraDB permanently tombstones deleted content-addressed _docIDs (derived from initial field values). Vary at least one field value to create a new document, or update existing documents in place instead of deleting and recreating identical content"
                            ),
                            DB_TOOL_NAME,
                            json!({"argv": ["help", "mutate", operation]}),
                        ))
                    } else {
                        Err(error)
                    }
                }
            }
        }
    }

    async fn in_transaction(
        &self,
        txn: &ConfigApplyTxn<'_>,
        args: &WriteParams,
        plan: WritePlan<'_>,
    ) -> std::result::Result<Value, WriteFailure> {
        let WritePlan {
            operation,
            preview,
            collection,
            limit,
            filter,
            input,
        } = plan;
        let schema = txn.collection_version(collection).await?.ok_or_else(|| {
            if self.capabilities.has_schema {
                recovery(
                    format!("collection {collection:?} was not found"),
                    DB_TOOL_NAME,
                    json!({"argv": ["schema", "collection", "list"]}),
                )
            } else {
                recovery(
                    format!(
                        "collection {collection:?} was not found; granted write collections: {:?}",
                        self.collections
                    ),
                    DB_TOOL_NAME,
                    json!({"argv": ["help", "mutate"]}),
                )
            }
        })?;
        let version: ::schema::CollectionVersion =
            serde_json::from_value(schema.clone()).map_err(anyhow::Error::from)?;
        let mut input = input;
        if let Some(input) = &mut input {
            let mut available_fields: Vec<&str> = version
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .filter(|name| !name.starts_with('_'))
                .collect();
            available_fields.sort_unstable();
            for (name, value) in input.iter_mut() {
                gents_store::graphql::validate_graphql_name(name).map_err(anyhow::Error::from)?;
                if name.starts_with('_') {
                    return Err(anyhow!("internal field {name:?} cannot be written").into());
                }
                let field = version
                    .fields
                    .iter()
                    .find(|f| &f.name == name)
                    .ok_or_else(|| {
                        let fields_list = if available_fields.is_empty() {
                            "none".to_owned()
                        } else {
                            available_fields.join(", ")
                        };
                        let next = if self.capabilities.allows_query(collection) {
                            json!({"argv": ["query", "fields"], "options": {"collection": collection}})
                        } else if self.capabilities.has_schema {
                            json!({"argv": ["schema", "collection", "get", collection]})
                        } else {
                            json!({"argv": ["help", "mutate"]})
                        };
                        recovery(
                            format!(
                                "unknown field {name:?} on {collection}; available fields: {fields_list}"
                            ),
                            DB_TOOL_NAME,
                            next,
                        )
                    })?;
                if value.as_array().is_some_and(Vec::is_empty) && field.kind.is_array() {
                    *value = Value::Null;
                }
            }
        }
        let before = if operation == "create" {
            Value::Null
        } else {
            if let Some(filter) = filter.as_ref() {
                gents_session::defra_tools::defra_query::validate_filter(
                    txn,
                    collection,
                    filter,
                    &CollectionScope::all(),
                )
                .await?;
            }
            let params = DefraQueryParams {
                collection: collection.into(),
                fields: vec!["_docID".into()],
                filter: filter.clone(),
                limit: Some((limit + 1) as u32),
            };
            let query = gents_session::defra_tools::defra_query::build_paged_query(
                &params,
                &CollectionScope::restricted(vec![collection.into()]),
                None,
                0,
            )?
            .replace("{ _docID }", "{ _docID _version { cid height fieldName } }");
            let rows = txn.execute(&query).await?["data"][collection].clone();
            if !rows.is_array() {
                return Err(anyhow!("DefraDB returned no target rows").into());
            }
            rows
        };
        let targets = if operation == "create" {
            1
        } else {
            before.as_array().unwrap().len()
        };
        let mut intent = args.clone();
        intent.options.remove("digest");
        intent.argv = vec![operation.into()];
        let digest = gents_protocol::digest::sha256_digest(
            serde_json::to_vec(&json!({"intent":intent,"schema":schema,"before":before}))
                .map_err(anyhow::Error::from)?,
        );
        let observation = Observation {
            operation: operation.into(),
            granted: self.collections.contains(collection),
            application: true,
            protected: false,
            credential: false,
            bounded: operation == "create" || filter.is_some(),
            targets,
            limit,
            preview,
            digest_matches: args.options.get("digest").and_then(Value::as_str)
                == Some(digest.as_str()),
        };
        if !observation.admitted() && (preview || observation.digest_matches) {
            if targets == 0 {
                if self.capabilities.allows_query(collection) {
                    return Err(recovery(
                        format!(
                            "selected 0 targets in {collection}; no matching records found. Check options.filter or query existing rows in {collection} first before previewing"
                        ),
                        DB_TOOL_NAME,
                        json!({
                            "argv": ["query", "find"],
                            "options": {
                                "collection": collection,
                                "fields": ["_docID"],
                                "limit": 10
                            }
                        }),
                    ));
                }
                return Err(recovery(
                    format!(
                        "selected 0 targets in {collection}; no matching records found. Adjust options.filter before previewing"
                    ),
                    DB_TOOL_NAME,
                    json!({"argv": ["help", "mutate", operation]}),
                ));
            }
            return Err(recovery(
                format!(
                    "selected {targets} targets; expected 1–{limit}. Narrow options.filter (or raise options.max_targets up to 100) before previewing"
                ),
                DB_TOOL_NAME,
                db_mutate_args(&preview_call(args)),
            ));
        }
        let mut next = intent.clone();
        next.options.insert("digest".into(), json!(digest));
        if preview {
            return Ok(
                json!({"effect":{"operation":operation,"collection":collection,"target_count":targets,"input":input,"targets":if operation=="create"{Value::Null}else{before}},"next_call":{"tool":DB_TOOL_NAME,"args":db_mutate_args(&next)},"metadata":{"committed":false,"digest":digest}}),
            );
        }
        if !observation.may_apply() {
            return Err(recovery(
                "missing or stale digest; inspect a fresh preview before applying its next_call",
                DB_TOOL_NAME,
                db_mutate_args(&preview_call(args)),
            ));
        }
        let target_filter = if operation == "create" {
            String::new()
        } else {
            let ids = before
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    row["_docID"]
                        .as_str()
                        .context("write preview row missing physical document ID")
                })
                .collect::<Result<Vec<_>>>()?;
            let rendered = gents_store::graphql::graphql_string_list_literal(ids);
            format!("docIDs: {rendered}")
        };
        let field = format!("{operation}_{collection}");
        let (mutation, variables) = if operation == "delete" {
            (
                format!("mutation {{ delete_{collection}({target_filter}) {{ _docID }} }}"),
                json!({}),
            )
        } else {
            let comma = if target_filter.is_empty() { "" } else { ", " };
            (
                format!("mutation($input: {collection}MutationInputArg!) {{ {field}({target_filter}{comma}input: $input) {{ _docID }} }}"),
                json!({"input": input}),
            )
        };
        let response = txn.execute_with_variables(&mutation, &variables).await?;
        let receipts = gents_store::graphql::mutation_documents(&response, &field)
            .map_err(anyhow::Error::from)?;
        let Some(receipts) = receipts.filter(|rows| rows.len() == targets) else {
            return Err(anyhow!(
                "mutation receipt differs from observed target count; transaction rolled back: {response}"
            )
            .into());
        };
        Ok(
            json!({"effect":{"operation":operation,"collection":collection,"affected_count":targets,"documents":receipts},"committed":true}),
        )
    }
}

impl Tool for WriteTool {
    const NAME: &'static str = DB_TOOL_NAME;
    type Error = WriteError;
    type Args = WriteParams;
    type Output = String;
    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.into(),
            description: "Create, update or delete application documents within your exact collection grant via db mutate.".into(),
            parameters: json!({
                "type": "object",
                "required": ["argv"],
                "additionalProperties": false,
                "properties": {
                    "argv": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                    "collection": {"type": "string"},
                    "options": {"type": "object", "additionalProperties": true}
                }
            }),
        }
    }
    async fn call(
        &self,
        args: WriteParams,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> std::result::Result<String, WriteError> {
        match self.run(&args).await {
            Ok(value) => serde_json::to_string(
                &gents_session::session::output_render::Ordered::reading_order(
                    value,
                    &["effect", "next_call", "metadata", "committed"],
                ),
            )
            .map_err(|e| WriteError(e.to_string())),
            Err(error) => {
                let next = match &error {
                    WriteFailure::Recovery(v) => v.recovery.clone(),
                    _ => json!({"tool":DB_TOOL_NAME,"args":{"argv":["help","mutate"]}}),
                };
                let error = error.erased();
                Err(WriteError(
                    json!({"error":format!("{error:#}"),"recovery":next}).to_string(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests;
