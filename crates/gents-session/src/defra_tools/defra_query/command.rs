use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::relation::{self, ResolveError, SelectionRefusal};
use super::schema::discovery_payload;
use super::{build_query, db_query_args, CollectionScope, DefraQueryParams};
use gents_protocol::tool_names::DB_TOOL_NAME;
use gents_store::config_client::schema_introspection::{
    parse_installed_collections, validate_identifier, INSTALLED_COLLECTIONS_QUERY,
};
use gents_store::config_client::{ConfigClientError, ConfigRead, RerunNote, TransactionFailure};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CollectionDiscoveryError(String);

#[derive(Debug, thiserror::Error)]
pub enum QueryCommandError {
    #[error(transparent)]
    Discovery(#[from] CollectionDiscoveryError),
    #[error(transparent)]
    Refused(#[from] SelectionRefusal),
    #[error(fmt = gents_protocol::error_chain::held)]
    Access(#[from] ConfigClientError),
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

impl QueryCommandError {
    /// A transparent variant hides the error it wraps from `source()`, so the
    /// erased form is the wrapped error itself, which callers that classify an
    /// `anyhow` chain still find.
    pub(super) fn erased(self) -> anyhow::Error {
        match self {
            Self::Discovery(error) => error.into(),
            Self::Refused(error) => error.into(),
            Self::Access(error) => error.into(),
            Self::Other(error) => error,
        }
    }
}

impl TransactionFailure for QueryCommandError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Access(error) => Some(error),
            Self::Other(error) => TransactionFailure::config_client_error(error),
            Self::Discovery(_) | Self::Refused(_) => None,
        }
    }

    fn rerun_requested(&self) -> Option<&RerunNote> {
        match self {
            Self::Access(error) => TransactionFailure::rerun_requested(error),
            Self::Other(error) => TransactionFailure::rerun_requested(error),
            Self::Discovery(_) | Self::Refused(_) => None,
        }
    }
}

impl From<ResolveError> for QueryCommandError {
    fn from(error: ResolveError) -> Self {
        match error {
            ResolveError::Refused(refusal) => Self::Refused(refusal),
            ResolveError::Other(error) => Self::Other(error),
        }
    }
}

pub(super) fn collection_guidance(
    has_schema: bool,
    holds_tools: bool,
    scope: Option<&CollectionScope>,
) -> String {
    let mut parts =
        vec!["collection names a GraphQL type, not a datastore surface or tool".to_owned()];
    if has_schema {
        parts.push("discover names with db schema collection list".to_owned());
    } else if let Some(scope) = scope {
        parts.push(scope.discovery_hint());
    }
    if holds_tools {
        parts.push("inspect a surface with config datastore get SURFACE_ID".to_owned());
    }
    parts.join("; ")
}

async fn discover_visible_collections(
    access: &dyn ConfigRead,
    scope: &CollectionScope,
) -> Result<(Vec<String>, Vec<String>)> {
    if matches!(scope, CollectionScope::None) {
        return Ok((Vec::new(), Vec::new()));
    }
    let response = access.execute_read(INSTALLED_COLLECTIONS_QUERY).await?;
    let mut app = Vec::new();
    let mut runtime = Vec::new();
    for name in parse_installed_collections(response.get("data")) {
        if !scope.allows(&name) {
            continue;
        }
        if gents_store::schema::catalog::is_runtime_collection(&name) {
            runtime.push(name);
        } else {
            app.push(name);
        }
    }
    Ok((app, runtime))
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QueryParams {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Value>,
}

impl From<DefraQueryParams> for QueryParams {
    fn from(args: DefraQueryParams) -> Self {
        let discovery = args.is_discovery();
        let mut options = Map::new();
        if !discovery {
            options.insert("fields".into(), json!(args.fields));
        }
        if let Some(filter) = args.filter {
            options.insert("filter".into(), filter);
        }
        if let Some(limit) = args.limit {
            options.insert("limit".into(), json!(limit));
        }
        Self {
            argv: vec![if discovery { "fields" } else { "find" }.into()],
            collection: Some(args.collection),
            options,
        }
    }
}

/// The words a model reaches for when it wants to change a document.
const WRITE_VERBS: [&str; 7] = [
    "write", "create", "insert", "update", "delete", "mutate", "add",
];

/// The write verb `args` asks `query` for, which only reads.
pub(super) fn write_verb(args: &QueryParams) -> Option<&str> {
    args.argv
        .first()
        .map(String::as_str)
        .filter(|verb| WRITE_VERBS.contains(verb))
}

const COMMANDS: [&str; 5] = ["fields", "find", "count", "search", "explain"];

pub fn query_help(command: Option<&str>, has_schema: bool, holds_tools: bool) -> Result<String> {
    match command {
        None => {
            let mut text = String::from("db query reads documents. argv: [query,fields], [query,find], [query,count], [query,search], [query,explain], [help,query,COMMAND]. Pass the collection in options.collection (never in argv). options.fields:[...] is required on find, search, and explain (explicit field names, no \"*\"). fields lists names/types; find returns a bounded page; count totals matching rows; search ranks by BM25 keywords or vector similarity; explain inspects a native plan without running it (or measures execution with mode:\"execute\").");
            if holds_tools {
                text.push_str(" Configuration uses config.");
            }
            if has_schema {
                text.push_str(" Definitions use db schema.");
            }
            Ok(text)
        }
        Some("fields") => Ok("{argv:[\"query\",\"fields\"],options:{collection:\"Shipment\"}}. Returns available schema field names, types, and indexes (field_count is schema fields, not documents; use count for row totals). Omit options.collection to list the collections visible in this agent's query scope.".to_owned()),
        Some("find") => Ok("{argv:[\"query\",\"find\"],options:{collection:\"Shipment\",fields:[\"reference\",\"status\",\"carrier.name\"],filter:{status:{_eq:\"queued\"}},order:[{priority:\"ASC\"}],offset:0,limit:20}}. Explicit field names are required (no \"*\"; discover with argv:[\"query\",\"fields\"]); relation.field reads a related document's field, one relationship deep. A list relationship shows up to 20 per row; truncated_relations names rows with more. Grants and ACP apply to related documents. Default limit 50, maximum 1000; offset ≤100000. Orders use ASC/DESC; _docID is appended as a tie-breaker. Pagination observes the current datastore, not a retained snapshot. Filters use native DefraDB operators: _eq,_neq,_gt,_geq,_lt,_leq,_in,_nin,_like,_nlike,_ilike,_nilike; compose with _and,_or,_not; cross a relationship as {carrier:{name:{_eq:\"Ada\"}}}. A repeated key keeps only the last, so join conditions on one field with _and. Use search for BM25 keywords or vector similarity. Truncated strings: [\"help\",\"query\",\"field_page\"]. Provenance: [\"help\",\"query\",\"signer\"].".to_owned()),
        Some("field_page") => Ok("{argv:[\"query\",\"find\"],options:{collection:\"Shipment\",fields:[\"notes\"],field_page:{doc_id:\"DOC_ID\",field:\"notes\",offset_bytes:0}}} reads a truncated string; field_recovery names the call. Later pages require expected_hash from value_hash; offsets are UTF-8 byte boundaries. Changed values require restarting at zero. Empty values and offset at end return a complete empty page. Field must remain in fields; existing filters and authorization apply. Not combinable with offset, order or signer.".to_owned()),
        Some("signer") => Ok("Set options.signer:true on find to add _signer:{created,latest,writers,unsigned}, the document's provenance from its verified version signatures: the DIDs behind its first and newest versions (null when unsigned or ambiguous), every DID that signed any version (an edit in between shows here even when created and latest agree), and unsigned:true when some version cannot be attributed (unsigned, or missing from the readable history). Not combinable with field_page.".to_owned()),
        Some("search") => {
            let mut text = String::from("Ranks rows, highest _score first. Keywords: {argv:[\"query\",\"search\"],options:{collection:\"Reports\",fields:[\"duty\"],search_fields:[\"duty\"],text:\"crew duty\",limit:5}} scores BM25 over String fields; zero-score rows may follow matches. Vectors: options:{collection:\"Items\",fields:[\"sku\"],vector_field:\"coordinates\",vector:[0.1,0.2,0.3]} scores by the field's vector index metric. Default limit 10, maximum 1000. fields, filter and order work as in find.");
            if has_schema {
                text.push_str(" Indexes: [\"help\",\"schema\",\"indexes\",\"fulltext\"] | [\"help\",\"schema\",\"indexes\",\"vector\"].");
            }
            Ok(text)
        }
        Some("explain") => Ok("{argv:[\"query\",\"explain\"],options:{collection:\"Shipment\",fields:[\"reference\"],filter:{status:{_eq:\"queued\"}},limit:20,mode:\"simple\"}}. Uses the same fields/filter/order/offset/limit and scope as find. Default simple inspects the native plan without executing the query. Set mode:execute only when the user requests measured execution; this runs the bounded read and returns native execution metrics. Execution metrics describe native work, not a matching-row total; use count for that. No mutations. Index observations are native plan facts; recommendations for other workloads are inferences.".to_owned()),
        Some("count") => Ok("{argv:[\"query\",\"count\"],options:{collection:\"Shipment\",filter:{status:{_eq:\"queued\"}}}}. Returns total_count from DefraDB COUNT over every matching row; no fields/limit/offset/order.".to_owned()),
        _ => bail!("unknown query command; call db with {{\"argv\":[\"help\",\"query\"]}}"),
    }
}

pub fn build_paged_query(
    params: &DefraQueryParams,
    scope: &CollectionScope,
    order: Option<&Value>,
    offset: u32,
) -> Result<String> {
    ensure!(
        offset <= 100_000,
        "offset exceeds 100000; use a narrower filter"
    );
    let base = build_query(params, scope)?;
    let mut orders = Vec::new();
    if let Some(value) = order {
        let entries: Vec<&Value> = match value {
            Value::Object(_) => vec![value],
            Value::Array(entries) => entries.iter().collect(),
            _ => bail!("order must be an object or array of single-field objects"),
        };
        ensure!(
            !entries.is_empty() && entries.len() <= 16,
            "order must contain 1–16 fields"
        );
        for entry in entries {
            let obj = entry
                .as_object()
                .filter(|v| v.len() == 1)
                .context("each order entry must contain one field and ASC or DESC")?;
            let (field, direction) = obj.iter().next().unwrap();
            let direction = direction
                .as_str()
                .filter(|v| matches!(*v, "ASC" | "DESC"))
                .context("order direction must be ASC or DESC")?;
            let guard = DefraQueryParams {
                fields: vec![field.clone()],
                ..params.clone()
            };
            build_query(&guard, scope)?;
            orders.push((field.clone(), direction));
        }
    }
    if !orders.iter().any(|(field, _)| field == "_docID") {
        orders.push(("_docID".into(), "ASC"));
    }
    let rendered = orders
        .iter()
        .map(|(field, direction)| format!("{{ {field}: {direction} }}"))
        .collect::<Vec<_>>()
        .join(", ");
    let insertion = base
        .rfind(") {")
        .context("query renderer omitted argument boundary")?;
    let mut out = base;
    out.insert_str(
        insertion,
        &format!(", order: [{rendered}], offset: {offset}"),
    );
    Ok(out)
}

pub async fn execute_command(
    access: &dyn ConfigRead,
    args: &QueryParams,
    scope: &CollectionScope,
) -> Result<Value> {
    execute_typed_command(
        access,
        args,
        scope,
        None,
        super::QueryHelpCapabilities::default(),
    )
    .await
    .map_err(QueryCommandError::erased)
}

/// `find` keeping only the rows `signed_by` wrote every version of
/// ([`gents_store::provenance::DocumentSigners::signed_only_by`]). The result
/// carries `scanned_count`, the rows read before the filter, so a page the
/// filter shortened still says where the next one starts.
pub(crate) async fn execute_find_signed_by(
    access: &dyn ConfigRead,
    args: &QueryParams,
    scope: &CollectionScope,
    signed_by: Option<&str>,
) -> Result<Value> {
    execute_typed_command(
        access,
        args,
        scope,
        signed_by,
        super::QueryHelpCapabilities::default(),
    )
    .await
    .map_err(QueryCommandError::erased)
}

fn positional_collection_refusal(args: &QueryParams, verb: &str, extra: &str) -> SelectionRefusal {
    let mut corrected = args.clone();
    corrected.argv = vec![verb.to_owned()];
    let message = match args.collection.as_deref() {
        None => {
            corrected.collection = Some(extra.to_owned());
            let fields_note = if matches!(verb, "find" | "search" | "explain")
                && !args.options.contains_key("fields")
            {
                " (and pass options.fields, or discover fields with argv:[\"query\", \"fields\"])"
            } else {
                ""
            };
            format!(
                "db query argv takes only [\"query\", {verb:?}]; pass {extra:?} in options.collection instead{fields_note}"
            )
        }
        Some(existing) if existing == extra => {
            format!(
                "db query argv takes only [\"query\", {verb:?}]; omit {extra:?} from argv and keep it in options.collection"
            )
        }
        Some(_) => {
            format!(
                "db query argv takes only [\"query\", {verb:?}]; put the collection name in options.collection, not argv"
            )
        }
    };
    SelectionRefusal {
        message,
        next_call: json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)}),
    }
}

const EXPLAIN_OPTIONS: &[&str] = &["fields", "filter", "limit", "offset", "order", "mode"];

fn extract_explain_mode(value: &Value) -> Option<&'static str> {
    let raw = match value {
        Value::String(mode) => Some(mode.as_str()),
        Value::Object(obj) => obj
            .get("mode")
            .or_else(|| obj.get("type"))
            .and_then(Value::as_str),
        _ => None,
    };
    match raw {
        Some("simple") => Some("simple"),
        Some("execute") => Some("execute"),
        _ => None,
    }
}

fn rewrite_to_explain(args: &QueryParams, mode_source_key: &str) -> QueryParams {
    let mode = args
        .options
        .get(mode_source_key)
        .and_then(extract_explain_mode)
        .or_else(|| args.options.get("mode").and_then(extract_explain_mode));
    let mut corrected = args.clone();
    corrected.argv = vec!["explain".into()];
    corrected
        .options
        .retain(|key, _| EXPLAIN_OPTIONS.contains(&key.as_str()));
    match mode {
        Some(mode) => {
            corrected.options.insert("mode".into(), json!(mode));
        }
        None => {
            corrected.options.remove("mode");
        }
    }
    corrected
}

fn unknown_option_error(
    args: &QueryParams,
    command: &str,
    key: &str,
    allowed: &[&str],
) -> QueryCommandError {
    if command == "find" && key == "explain" {
        if args.options.get("explain") == Some(&Value::Bool(false)) {
            let mut corrected = args.clone();
            corrected.options.remove("explain");
            return SelectionRefusal {
                message: "unknown option \"explain\"; find does not take an explain option. Omit it for find, or use argv:[\"query\",\"explain\"] to inspect a native query plan".into(),
                next_call: json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)}),
            }
            .into();
        }
        let corrected = rewrite_to_explain(args, "explain");
        let fields_note = if corrected.options.contains_key("fields") {
            ""
        } else {
            " (and pass options.fields, or discover fields with argv:[\"query\",\"fields\"])"
        };
        return SelectionRefusal {
            message: format!(
                "unknown option \"explain\"; find does not accept an explain option. Use the dedicated argv:[\"query\",\"explain\"] command (with optional options.mode:\"simple\" or \"execute\") instead{fields_note}"
            ),
            next_call: json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)}),
        }
        .into();
    }
    if command == "find"
        && key == "mode"
        && args
            .options
            .get("mode")
            .and_then(extract_explain_mode)
            .is_some()
    {
        let corrected = rewrite_to_explain(args, "mode");
        return SelectionRefusal {
            message: "unknown option \"mode\"; options.mode belongs to the dedicated argv:[\"query\",\"explain\"] command (\"simple\" or \"execute\"), not find".into(),
            next_call: json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)}),
        }
        .into();
    }
    if command == "explain" && matches!(key, "explain" | "type") {
        let corrected = rewrite_to_explain(args, key);
        return SelectionRefusal {
            message: format!(
                "unknown option {key:?}; explain selects its mode with options.mode (\"simple\" or \"execute\"), not options.{key}"
            ),
            next_call: json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)}),
        }
        .into();
    }
    if command == "search" && matches!(key, "query" | "keywords") {
        let next_call =
            if !args.options.contains_key("text") && args.options.contains_key("search_fields") {
                let mut corrected = args.clone();
                if let Some(val) = corrected.options.remove(key) {
                    corrected.options.insert("text".into(), val);
                }
                json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)})
            } else {
                json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query", "search"]}})
            };
        return SelectionRefusal {
            message: format!(
                "unknown option {key:?}; for BM25 keyword search use options.text with options.search_fields (not {key:?}). Accepted options: {allowed:?}"
            ),
            next_call,
        }
        .into();
    }
    if command == "count" && matches!(key, "fields" | "limit" | "offset" | "order") {
        let mut corrected = args.clone();
        for unsupported in ["fields", "limit", "offset", "order"] {
            corrected.options.remove(unsupported);
        }
        return SelectionRefusal {
            message: format!(
                "unknown option {key:?}; count returns total_count across all matching rows using only options.filter (no fields/limit/offset/order). Use find to read field values."
            ),
            next_call: json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)}),
        }
        .into();
    }
    if key == "sort" && allowed.contains(&"order") {
        let next_call = if !args.options.contains_key("order") {
            let mut corrected = args.clone();
            if let Some(val) = corrected.options.remove("sort") {
                corrected.options.insert("order".into(), val);
            }
            json!({"tool": DB_TOOL_NAME, "args": db_query_args(&corrected)})
        } else {
            json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query", command]}})
        };
        return SelectionRefusal {
            message: format!(
                "unknown option \"sort\"; use options.order (e.g. [{{\"field\":\"ASC\"}}]), not \"sort\". Accepted options: {allowed:?}"
            ),
            next_call,
        }
        .into();
    }
    if command == "find" && matches!(key, "pages" | "page") {
        return SelectionRefusal {
            message: format!(
                "unknown option {key:?}; find paginates rows using options.limit and options.offset, and reads a truncated long field with options.field_page:{{doc_id,field,offset_bytes}}. Accepted options: {allowed:?}"
            ),
            next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query", "find"]}}),
        }
        .into();
    }
    anyhow!("unknown option {key:?}; accepted options: {allowed:?}").into()
}

pub(super) async fn execute_typed_command(
    access: &dyn ConfigRead,
    args: &QueryParams,
    scope: &CollectionScope,
    signed_by: Option<&str>,
    capabilities: super::QueryHelpCapabilities,
) -> std::result::Result<Value, QueryCommandError> {
    let mut argv = args.argv.iter().map(String::as_str).collect::<Vec<_>>();
    let dash_help = argv.last() == Some(&"--help");
    if dash_help {
        argv.pop();
        argv.insert(0, "help");
    }
    if argv.first() == Some(&"help") {
        if !dash_help && !args.options.is_empty() {
            let mut help_argv = vec!["help".to_owned(), "query".to_owned()];
            help_argv.extend(args.argv.iter().skip(1).cloned());
            return Err(SelectionRefusal {
                message: "help accepts argv only (omit options)".into(),
                next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": help_argv}}),
            }
            .into());
        }
        if argv.len() > 2 {
            return Err(anyhow!("help accepts one command").into());
        }
        return Ok(json!({
            "help": query_help(argv.get(1).copied(), capabilities.has_schema, capabilities.holds_tools)?
        }));
    }
    if let [verb, extra] = argv.as_slice() {
        if COMMANDS.contains(verb) && !extra.starts_with('-') {
            return Err(positional_collection_refusal(args, verb, extra).into());
        }
        if COMMANDS.contains(extra) && !verb.starts_with('-') && args.collection.is_none() {
            return Err(positional_collection_refusal(args, extra, verb).into());
        }
    }
    if argv.len() != 1 {
        if let Some(flag) = argv.iter().find(|word| word.starts_with('-')) {
            return Err(SelectionRefusal {
                message: format!(
                    "db query accepts structured JSON options, not CLI flags like {flag:?}; put only [\"query\", VERB] in argv and pass parameters in options (options.collection, options.fields, etc.)"
                ),
                next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
            }
            .into());
        }
        let detail = if let Some(verb) = argv.first().filter(|verb| COMMANDS.contains(verb)) {
            format!(
                "db query argv takes only [\"query\", {verb:?}] (got {} args); pass the collection in options.collection and field list in options.fields, never extra positional tokens in argv",
                argv.len()
            )
        } else {
            "db query argv takes only [\"query\", VERB] where VERB is fields|find|count|search|explain; pass options.collection and options.fields instead of extra argv tokens".to_owned()
        };
        return Err(SelectionRefusal {
            message: detail,
            next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
        }
        .into());
    }
    let command = argv[0];
    if !COMMANDS.contains(&command) {
        return Err(SelectionRefusal {
            message: format!(
                "unknown query command {command:?}; valid commands are {}. Call db with {{\"argv\":[\"help\",\"query\"]}}",
                COMMANDS.join(", ")
            ),
            next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": ["help", "query"]}}),
        }
        .into());
    }
    if command == "fields" && args.collection.is_none() {
        if let Some(key) = args.options.keys().next() {
            return Err(unknown_option_error(args, "fields", key, &[]));
        }
        let (app, runtime) = discover_visible_collections(access, scope).await?;
        let collections = if !app.is_empty() {
            app.clone()
        } else {
            runtime.clone()
        };
        let first = app.first().or_else(|| runtime.first());
        let next_call = match first {
            Some(name) => json!({
                "tool": DB_TOOL_NAME,
                "args": {"argv": ["query", "fields"], "options": {"collection": name}}
            }),
            None if capabilities.has_schema => json!({
                "tool": DB_TOOL_NAME,
                "args": {"argv": ["schema", "collection", "list"]}
            }),
            None => json!({
                "tool": DB_TOOL_NAME,
                "args": {"argv": ["help", "query"]}
            }),
        };
        let note = if collections.is_empty() {
            "No installed collections are currently visible in this agent's query scope."
        } else if !app.is_empty() && !runtime.is_empty() {
            "Showing installed application collections; internal runtime collections are summarized by count. Pass options.collection with next_call to inspect a collection's fields."
        } else {
            "Pass options.collection with next_call to inspect a collection's fields."
        };
        let mut payload = json!({
            "collections": collections,
            "application_collections": app,
            "runtime_collections_count": runtime.len(),
            "discovery": true,
            "collection_count": collections.len(),
            "note": note,
            "next_call": next_call,
        });
        if !app.is_empty() && !runtime.is_empty() {
            payload["runtime_collections_sample"] =
                json!(runtime.iter().take(5).cloned().collect::<Vec<_>>());
        }
        return Ok(payload);
    }
    let guidance = collection_guidance(
        capabilities.has_schema,
        capabilities.holds_tools,
        Some(scope),
    );
    let collection = args
        .collection
        .as_deref()
        .ok_or_else(|| CollectionDiscoveryError(format!("collection is required; {guidance}")))?;
    validate_identifier(collection)
        .map_err(|error| CollectionDiscoveryError(format!("{error}; {guidance}")))?;
    scope.ensure_allowed(collection).map_err(|error| {
        if capabilities.holds_tools && !capabilities.tenant_bounded {
            anyhow!("{error}; update Tools.datastore.defra_query_collections to widen query scope")
        } else {
            error
        }
    })?;
    let allowed: &[&str] = match command {
        "fields" => &[],
        "count" => &["filter"],
        "find" => &[
            "fields",
            "filter",
            "limit",
            "offset",
            "order",
            "field_page",
            "signer",
        ],
        "search" => &[
            "fields",
            "filter",
            "limit",
            "order",
            "search_fields",
            "text",
            "vector_field",
            "vector",
        ],
        "explain" => &["fields", "filter", "limit", "offset", "order", "mode"],
        _ => unreachable!(),
    };
    for key in args.options.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(unknown_option_error(args, command, key, allowed));
        }
    }
    let observed = relation::observe(access, collection)
        .await?
        .ok_or_else(|| {
            CollectionDiscoveryError(super::schema::unknown_collection_message_for(
                collection,
                capabilities.has_schema,
                capabilities.holds_tools,
                Some(scope),
            ))
        })?;
    if command == "fields" {
        let version = access.collection_version(collection).await.ok().flatten();
        return Ok(discovery_payload(&observed, version.as_ref()));
    }
    let requested: Vec<String> = if command == "count" {
        vec!["_docID".into()]
    } else {
        let raw_fields = match args.options.get("fields") {
            None | Some(Value::Null) => {
                return Err(SelectionRefusal {
                    message: "options.fields is required; call db with argv:[\"query\",\"fields\"] to discover names"
                        .into(),
                    next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": ["query", "fields"], "options": {"collection": collection}}}),
                }
                .into());
            }
            Some(Value::String(s)) if s.trim() == "*" => {
                return Err(SelectionRefusal {
                    message: "wildcard field \"*\" cannot be selected in find/search/explain; call db with argv:[\"query\",\"fields\"] to discover the collection's queryable fields, then pass explicit field names in options.fields".into(),
                    next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": ["query", "fields"], "options": {"collection": collection}}}),
                }
                .into());
            }
            Some(value) => value.clone(),
        };
        let fields: Vec<String> = serde_json::from_value(raw_fields)
            .context("options.fields must be an array of field names")?;
        if fields.iter().any(|field| field == "*") {
            return Err(SelectionRefusal {
                message: "wildcard field \"*\" must be the only entry (and cannot be mixed with other fields or selected in find/search/explain; legacy fields: [\"*\"] maps to argv:[\"query\",\"fields\"]). Call db with argv:[\"query\",\"fields\"] to discover the collection's queryable fields, then select explicit field names".into(),
                next_call: json!({"tool": DB_TOOL_NAME, "args": {"argv": ["query", "fields"], "options": {"collection": collection}}}),
            }
            .into());
        }
        fields
    };
    let (fields, relations) = relation::resolve(access, &observed, &requested, scope).await?;
    let limit: Option<u32> = args
        .options
        .get("limit")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .context("limit must be an unsigned integer")?;
    if command == "search" {
        let search_limit = limit.unwrap_or(10);
        if !(1..=super::MAX_LIMIT).contains(&search_limit) {
            return Err(anyhow!(
                "search limit must be 1–{}; call db with {{\"argv\":[\"help\",\"query\",\"search\"]}}",
                super::MAX_LIMIT
            )
            .into());
        }
    }
    let (limit_decision, effective_limit) = super::resolve_page_limit(limit);
    if command != "search"
        && command != "count"
        && matches!(limit_decision, super::PageLimitDecision::RefusedZero)
    {
        return Err(anyhow!(
            "limit must be at least 1 (default {}, max {}); omit limit to use the default",
            super::DEFAULT_LIMIT,
            super::MAX_LIMIT
        )
        .into());
    }
    let mut params = DefraQueryParams {
        collection: collection.into(),
        fields,
        filter: args.options.get("filter").cloned(),
        limit,
    };
    if !relations.is_empty() && !params.fields.iter().any(|field| field == "_docID") {
        params.fields.push("_docID".into());
    }
    build_query(&params, scope)?;
    if let Some(filter) = params.filter.as_ref() {
        super::native_filter::validate_filter(access, collection, filter, scope).await?;
    }
    let field_page: Option<super::field_page::FieldPage> = args
        .options
        .get("field_page")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .context("invalid field_page")?;
    let signer = match args.options.get("signer") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return Err(anyhow!("signer must be true or false").into()),
    };
    if signed_by.is_some() && command != "find" {
        return Err(anyhow!("a signer filter applies only to find").into());
    }
    let selected_fields = params.fields.clone();
    if let Some(page) = &field_page {
        if !relations.is_empty() {
            return Err(anyhow!(
                "field_page reads one field of this collection; omit relation.field"
            )
            .into());
        }
        page.validate(&selected_fields)?;
        if args.options.contains_key("offset") || args.options.contains_key("order") {
            return Err(anyhow!("field_page cannot combine with row offset/order").into());
        }
        if signer {
            return Err(anyhow!(
                "field_page cannot combine with signer; read _signer with find without field_page"
            )
            .into());
        }
        let exact = json!({"_docID":{"_eq":page.doc_id}});
        params.filter = Some(match params.filter.take().filter(|v| !v.is_null()) {
            Some(filter) => json!({"_and":[filter, exact]}),
            None => exact,
        });
        params.fields = vec![page.field.clone(), "_docID".into()];
        params.fields.dedup();
        params.limit = Some(1);
    } else if matches!(command, "find" | "search")
        && !params.fields.iter().any(|field| field == "_docID")
    {
        params.fields.push("_docID".into());
    }
    let mut page_offset: u32 = 0;
    let query = if command == "count" {
        let filter = params
            .filter
            .as_ref()
            .filter(|v| !v.is_null())
            .map(super::render::render_filter)
            .transpose()?;
        let arguments = filter.map(|f| format!("filter: {f}")).unwrap_or_default();
        format!("{{ COUNT({collection}: {{ {arguments} }}) }}")
    } else if command == "search" {
        super::search::build_search_query(&params, scope, &observed, &args.options)?
    } else {
        page_offset = args
            .options
            .get("offset")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .context("offset must be an unsigned integer")?
            .unwrap_or(0);
        build_paged_query(&params, scope, args.options.get("order"), page_offset)?
    };
    let query = if relations.is_empty() {
        query
    } else {
        let selection = query
            .rfind(" } }")
            .context("query renderer omitted selection boundary")?;
        let mut query = query;
        query.insert_str(selection, &relation::render(&relations));
        query
    };
    let mode = if command == "explain" {
        let mode = args
            .options
            .get("mode")
            .map(|v| v.as_str().context("mode must be simple or execute"))
            .transpose()?
            .unwrap_or("simple");
        if !matches!(mode, "simple" | "execute") {
            return Err(anyhow!(
                "mode must be simple or execute; call db with {{\"argv\":[\"help\",\"query\",\"explain\"]}}"
            )
            .into());
        }
        Some(mode)
    } else {
        None
    };
    let query = if let Some(mode) = mode {
        format!("query @explain(type: {mode}) {query}")
    } else {
        query
    };
    let response = access.execute_read(&query).await.map_err(|error| {
        let error = anyhow::Error::from(error);
        let diagnostic =
            super::diagnose_failed_query(&params, Some(&observed.schema), &format!("{error:#}"));
        error.context(format!(
            "{diagnostic}; recovery: {}",
            json!({"tool":DB_TOOL_NAME,"args":{"argv":["help","query",command]}})
        ))
    })?;
    if let Some(mode) = mode {
        let plan = response["data"]["explain"].clone();
        if !plan.is_object() {
            return Err(anyhow!(
                "DefraDB returned no explain plan; call db with {{\"argv\":[\"help\",\"query\",\"explain\"]}}"
            )
            .into());
        }
        if serde_json::to_vec(&plan)
            .map_err(anyhow::Error::from)?
            .len()
            > 65536
        {
            return Err(anyhow!(
                "native plan exceeds 65536 bytes; narrow the fields/filter and repeat query explain"
            )
            .into());
        }
        let mut observations = Vec::new();
        collect_plan_observations(&plan, &mut observations);
        let findings = if observations.is_empty() {
            vec!["Native plan returned; inspect plan for its operators.".to_string()]
        } else {
            observations
        };
        let next_call = if mode == "simple" {
            let mut measured = args.clone();
            measured.options.insert("mode".into(), json!("execute"));
            json!({"when":"Only when the user requests measured execution", "tool":DB_TOOL_NAME,"args":db_query_args(&measured)})
        } else {
            let mut opts = Map::new();
            opts.insert("collection".into(), json!(collection));
            if let Some(filter) = &params.filter {
                opts.insert("filter".into(), filter.clone());
            }
            json!({"tool":DB_TOOL_NAME,"args":{"argv":["query","count"],"options":opts}})
        };
        return Ok(
            json!({"findings":findings,"plan":plan,"next_call":next_call,"mode":mode,"collection":collection}),
        );
    }
    if command == "count" {
        return Ok(json!({"total_count":response["data"]["COUNT"],"collection":collection}));
    }
    let mut rows = response["data"][collection].clone();
    if !rows.is_array() {
        return Err(anyhow!("DefraDB returned no collection result").into());
    }
    let scanned_count = rows.as_array().unwrap().len();
    let mut signers = Vec::new();
    if command == "find" && (signer || signed_by.is_some()) {
        for row in rows.as_array().unwrap() {
            let doc_id = row["_docID"]
                .as_str()
                .context("a find row came back without _docID")?;
            signers.push(
                gents_store::provenance::document_signers(access, doc_id)
                    .await
                    .map_err(anyhow::Error::from)
                    .with_context(|| format!("name the signers of document {doc_id}"))?,
            );
        }
        if let Some(only) = signed_by {
            let mut kept = signers.iter().map(|signers| signers.signed_only_by(only));
            rows.as_array_mut()
                .unwrap()
                .retain(|_| kept.next().unwrap_or(false));
            signers.retain(|signers| signers.signed_only_by(only));
        }
    }
    if let Some(page) = field_page {
        let rows = rows.as_array().unwrap();
        if rows.len() != 1 {
            return Err(anyhow!(
                "field_page document is unavailable under the resolved query filters and authorization"
            )
            .into());
        }
        return Ok(
            json!({"collection":collection,"field_page":page.read(&rows[0], &selected_fields)?}),
        );
    }
    let truncated_relations = relation::page_related(&mut rows, &relations);
    let recovery = if command == "find" {
        super::field_page::recovery_metadata(&rows)
    } else {
        Vec::new()
    };
    if signer {
        for (row, signers) in rows.as_array_mut().unwrap().iter_mut().zip(signers) {
            row["_signer"] = serde_json::to_value(signers).map_err(anyhow::Error::from)?;
        }
    }
    if !requested.iter().any(|field| field == "_docID") {
        for row in rows.as_array_mut().unwrap() {
            if let Some(object) = row.as_object_mut() {
                object.remove("_docID");
            }
        }
    }
    let returned_count = rows.as_array().unwrap().len();
    let total_bytes = serde_json::to_vec(&rows)
        .map_err(anyhow::Error::from)?
        .len();
    let truncated_fields = super::truncation_sidecar::truncated_fields(&rows);
    let truncated = super::truncate_field_strings(&mut rows);
    let mut result = json!({"results":rows,"returned_count":returned_count,"collection":collection,"truncated":truncated,"total_bytes":total_bytes});
    if !truncated_fields.is_empty() {
        result["truncated_fields"] = json!(truncated_fields);
    }
    if !recovery.is_empty() {
        result["field_recovery"] = json!(recovery);
    }
    if !truncated_relations.is_empty() {
        result["truncated_relations"] = json!(truncated_relations);
    }
    if command == "search" {
        result["ranking"] = json!(super::search::ranking_name(&args.options));
        let search_limit = limit.unwrap_or(10);
        if super::page_hit_cap(search_limit, scanned_count) {
            result["limit"] = json!(search_limit);
            result["limit_note"] = json!(format!(
                "search hit its limit of {search_limit} rows; raise options.limit up to {} to inspect more ranked matches",
                super::MAX_LIMIT
            ));
        }
    } else if command == "find" {
        let hit_cap = super::page_hit_cap(effective_limit, scanned_count);
        let next_offset = super::next_page_offset(page_offset, effective_limit, scanned_count);
        let clamped = matches!(limit_decision, super::PageLimitDecision::Clamped);
        if clamped || hit_cap {
            result["limit"] = json!(effective_limit);
        }
        if let Some(next) = next_offset {
            result["next_offset"] = json!(next);
        }
        match (clamped, hit_cap, next_offset) {
            (true, true, Some(next)) => {
                result["limit_note"] = json!(format!(
                    "requested limit {} exceeded the maximum of {} and was clamped to {effective_limit}; page hit its cap, pass options.offset: {next} for the next page",
                    limit.unwrap(),
                    super::MAX_LIMIT
                ));
            }
            (true, true, None) => {
                result["limit_note"] = json!(format!(
                    "requested limit {} exceeded the maximum of {} and was clamped to {effective_limit}; page hit its cap at the maximum offset ({}), narrow options.filter to read remaining rows",
                    limit.unwrap(),
                    super::MAX_LIMIT,
                    super::MAX_OFFSET
                ));
            }
            (true, false, _) => {
                result["limit_note"] = json!(format!(
                    "requested limit {} exceeded the maximum of {} and was clamped to {effective_limit}",
                    limit.unwrap(),
                    super::MAX_LIMIT
                ));
            }
            (false, true, Some(next)) => {
                result["limit_note"] = json!(format!(
                    "page hit its limit of {effective_limit} rows; pass options.offset: {next} for the next page or raise options.limit up to {}",
                    super::MAX_LIMIT
                ));
            }
            (false, true, None) => {
                result["limit_note"] = json!(format!(
                    "page hit its limit of {effective_limit} rows at the maximum offset ({}); narrow options.filter to read remaining rows",
                    super::MAX_OFFSET
                ));
            }
            (false, false, _) => {}
        }
    }
    if signed_by.is_some() {
        result["scanned_count"] = json!(scanned_count);
    }
    Ok(result)
}

fn collect_plan_observations(plan: &Value, out: &mut Vec<String>) {
    match plan {
        Value::Object(object) => {
            if let Some(scan) = object.get("scanNode").and_then(Value::as_object) {
                let collection = scan
                    .get("collectionName")
                    .and_then(Value::as_str)
                    .unwrap_or("collection");
                let counters = [
                    ("docFetches", "document fetches"),
                    ("fieldFetches", "field fetches"),
                    ("indexFetches", "index fetches"),
                ]
                .into_iter()
                .filter_map(|(key, label)| {
                    scan.get(key)
                        .and_then(Value::as_u64)
                        .map(|count| format!("{count} {label}"))
                })
                .collect::<Vec<_>>();
                let fact = if !counters.is_empty() {
                    format!(
                        "{collection}: native execution recorded {}.",
                        counters.join(", ")
                    )
                } else if let Some(index) = scan.get("indexName").and_then(Value::as_str) {
                    format!("{collection}: native plan selects index {index}.")
                } else {
                    format!("{collection}: native plan has no indexName; inspect its scan bounds, including direct document lookups.")
                };
                if !out.contains(&fact) {
                    out.push(fact);
                }
            }
            for value in object.values() {
                collect_plan_observations(value, out);
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_plan_observations(value, out);
            }
        }
        _ => {}
    }
}

pub fn render_result(value: Value) -> Result<String> {
    Ok(serde_json::to_string(
        &crate::session::output_render::Ordered::reading_order(
            value,
            &[
                "findings",
                "plan",
                "results",
                "field_page",
                "total_count",
                "collections",
                "application_collections",
                "collection_count",
                "fields",
                "field_count",
                "indexes",
                "truncated_fields",
                "truncated_relations",
                "field_recovery",
                "next_call",
                "mode",
                "returned_count",
                "next_offset",
                "limit",
                "limit_note",
                "collection",
                "ranking",
                "truncated",
                "total_bytes",
            ],
        ),
    )?)
}
