use anyhow::{bail, Context, Result};
use gents_session::defra_tools::defra_query::{unknown_collection_message, CollectionScope};
use gents_store::graphql::validate_collection_identifier;
use serde_json::{json, Value};

use crate::cli::args::{DocumentCommand, DocumentCreateArgs};
use crate::{print_json, resolve_config_access};

pub(crate) async fn dispatch(command: DocumentCommand) -> Result<()> {
    match command {
        DocumentCommand::Create(args) => create(args).await,
    }
}

fn parse_fields(collection: &str, fields: &str) -> Result<Value> {
    validate_collection_identifier(collection)?;
    CollectionScope::all().ensure_allowed(collection)?;
    if gents_store::collection::Collection::ALL
        .iter()
        .any(|owner| owner.graphql_type() == collection)
    {
        bail!("collection {collection:?} is canonical configuration; use its configuration command or pack install");
    }
    let raw: Box<serde_json::value::RawValue> =
        serde_json::from_str(fields).context("parsing --json as JSON")?;
    ensure_exact_integers(&raw)?;
    let fields: Value = serde_json::from_str(raw.get()).context("parsing --json as JSON")?;
    if !fields.as_object().is_some_and(|object| !object.is_empty()) {
        bail!("--json must be a non-empty JSON object of document fields");
    }
    if contains_empty_array(&fields) {
        bail!("--json must not contain an empty array; omit the field instead");
    }
    Ok(fields)
}

fn ensure_exact_integers(raw: &serde_json::value::RawValue) -> Result<()> {
    let text = raw.get();
    match text.as_bytes().first() {
        Some(b'{') => {
            let raw_fields: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
                serde_json::from_str(text)?;
            for value in raw_fields.values() {
                ensure_exact_integers(value)?;
            }
        }
        Some(b'[') => {
            let items: Vec<Box<serde_json::value::RawValue>> = serde_json::from_str(text)?;
            for value in &items {
                ensure_exact_integers(value)?;
            }
        }
        Some(b'-' | b'0'..=b'9')
            if !text.contains(['.', 'e', 'E'])
                && text.parse::<i64>().is_err()
                && text.parse::<u64>().is_err() =>
        {
            bail!("--json integer is outside the exact i64/u64 range; encode it as a string");
        }
        _ => {}
    }
    Ok(())
}

fn ensure_known_fields(collection: &str, fields: &Value, input_fields: &[String]) -> Result<()> {
    let unknown = fields
        .as_object()
        .into_iter()
        .flat_map(|object| object.keys())
        .find(|key| !input_fields.contains(key));
    match unknown {
        Some(key) => bail!("collection {collection:?} has no field {key:?}; check the field name"),
        None => Ok(()),
    }
}

fn contains_empty_array(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.is_empty() || items.iter().any(contains_empty_array),
        Value::Object(map) => map.values().any(contains_empty_array),
        _ => false,
    }
}

async fn resolve_policy_owner_did(
    access: &gents_store::config_client::ConfigAccess,
    home: Option<&std::path::Path>,
    graphql: Option<&str>,
) -> Result<Option<String>> {
    match access {
        gents_store::config_client::ConfigAccess::Graphql(endpoint) => {
            if graphql.is_none() {
                if let Ok(did) = gents_service::home_state::resolve_node_did(home, None) {
                    return Ok(Some(did));
                }
            }
            let status = crate::commands::status::fetch_runtime_status(endpoint)
                .await
                .with_context(|| {
                    format!(
                        "querying runtime status at {} for node DID required by --policy",
                        endpoint.url()
                    )
                })?;
            let node_did = status
                .get("node_did")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|did| !did.is_empty())
                .with_context(|| {
                    format!(
                        "runtime status at {} did not include node_did for --policy",
                        endpoint.url()
                    )
                })?;
            Ok(Some(node_did.to_owned()))
        }
        gents_store::config_client::ConfigAccess::Local(_) => Ok(None),
    }
}

async fn create(args: DocumentCreateArgs) -> Result<()> {
    let fields = parse_fields(&args.collection, &args.json)?;
    let mut authored_schema = nuclei::fs::read_to_string(&args.schema)
        .await
        .with_context(|| format!("reading authored SDL {}", args.schema.display()))?;
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    if !args.policies.is_empty() {
        let mut policy_files = Vec::with_capacity(args.policies.len());
        for path in &args.policies {
            let raw = nuclei::fs::read_to_string(path)
                .await
                .with_context(|| format!("reading authored policy {}", path.display()))?;
            policy_files.push((path.display().to_string(), raw));
        }
        let owner =
            resolve_policy_owner_did(&access, args.home.as_deref(), args.graphql.as_deref())
                .await?;
        let label = args.schema.display().to_string();
        let declared_policies =
            gents_pack::pack::collection_policy::DeclaredPackPolicies::parse_for_access(
                &access,
                owner.as_deref(),
                &label,
                &policy_files,
            )
            .await?;
        authored_schema = declared_policies.validate_and_render_sdl(&label, &authored_schema)?;
    }
    let input_type = gents_store::graphql::escape_graphql_string(&format!(
        "{}MutationInputArg",
        args.collection
    ));
    let query = format!(r#"{{ __type(name: "{input_type}") {{ inputFields {{ name }} }} }}"#);
    let schema = access.execute(&query).await?;
    let input_fields = schema
        .pointer("/data/__type/inputFields")
        .and_then(Value::as_array)
        .with_context(|| unknown_collection_message(&args.collection))?
        .iter()
        .map(|field| {
            field
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .context("invalid mutation input field in schema introspection")
        })
        .collect::<Result<Vec<_>>>()?;
    ensure_known_fields(&args.collection, &fields, &input_fields)?;
    let doc_id = gents_store::config_client::create_authored_document(
        &access,
        &args.collection,
        &fields,
        gents_store::config_client::DocumentSchemaSource::UserAuthored,
        &authored_schema,
    )
    .await?;
    print_json(&json!({ "collection": args.collection, "doc_id": doc_id }))
}
