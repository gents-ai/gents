use anyhow::{anyhow, bail, Context, Result};
use gents_loop::tool::ToolDefinition;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use gents_documents::{WriteToolDecl, WriteToolField, WriteToolFieldFill};
use gents_store::config_client::ConfigAccess;

mod input;
mod update;

pub(crate) use gents_store::config_client::schema_introspection::parameters as field_parameters;
pub(crate) use input::filled_value;
pub use input::validate_input as validate_field_input;
pub use update::{BoundedUpdateParams, BoundedUpdateTool};

pub fn field_literal(schema: &str, value: &Value) -> Result<String> {
    input::literal(schema, value)
}

const PLACEHOLDER_TOOL_NAME: &str = "defra_write";

#[derive(Debug)]
pub struct DefraWriteError {
    error: anyhow::Error,
    unconfirmed: bool,
}

impl DefraWriteError {
    pub fn unconfirmed(&self) -> bool {
        self.unconfirmed
    }
}

impl std::fmt::Display for DefraWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.error)
    }
}

impl std::error::Error for DefraWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error.root_cause())
    }
}

impl From<anyhow::Error> for DefraWriteError {
    fn from(error: anyhow::Error) -> Self {
        Self {
            error,
            unconfirmed: false,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(transparent)]
pub struct BoundedWriteParams(pub Map<String, Value>);

#[cfg(feature = "embedded-node")]
pub(super) fn local_field_types(
    access: &ConfigAccess,
    collection_name: &str,
    fields: &[WriteToolField],
    extra_keys: &[String],
) -> Result<BTreeMap<String, String>> {
    let ConfigAccess::Local(local) = access else {
        bail!("collection `{collection_name}` is read over HTTP at the call");
    };
    let collection = local
        .node()
        .get_collection(collection_name)?
        .ok_or_else(|| anyhow!("collection `{collection_name}` is not available"))?;
    field_types_of(collection_name, &collection, fields, extra_keys)
}

pub(super) async fn resolved_collection_field_types(
    access: &ConfigAccess,
    collection_name: &str,
    fields: &[WriteToolField],
    extra_keys: &[String],
) -> Result<BTreeMap<String, String>> {
    #[cfg(feature = "embedded-node")]
    if matches!(access, ConfigAccess::Local(_)) {
        return local_field_types(access, collection_name, fields, extra_keys);
    }
    let version = access
        .collection_version(collection_name)
        .await?
        .ok_or_else(|| anyhow!("collection `{collection_name}` is not available"))?;
    let collection: ::schema::CollectionVersion = serde_json::from_value(version)
        .with_context(|| format!("decoding the `{collection_name}` schema"))?;
    field_types_of(collection_name, &collection, fields, extra_keys)
}

fn field_types_of(
    collection_name: &str,
    collection: &::schema::CollectionVersion,
    fields: &[WriteToolField],
    extra_keys: &[String],
) -> Result<BTreeMap<String, String>> {
    let mut types = BTreeMap::new();
    for field in fields {
        let schema_field = collection
            .fields
            .iter()
            .find(|f| f.name == field.name)
            .ok_or_else(|| anyhow!("field `{}` is absent from `{collection_name}`", field.name))?;
        let schema = schema_field.kind.graphql_type_name();
        field_parameters(schema)?;
        if let Some(WriteToolFieldFill::Literal(literal)) = &field.fill {
            input::literal(schema, literal).with_context(|| {
                format!(
                    "literal fill on field `{}` does not match `{schema}`",
                    field.name
                )
            })?;
        }
        types.insert(field.name.clone(), schema.to_owned());
    }
    for key in extra_keys {
        if types.contains_key(key) {
            continue;
        }
        let schema_field = collection
            .fields
            .iter()
            .find(|f| f.name == *key)
            .ok_or_else(|| anyhow!("key field `{key}` is absent from `{collection_name}`"))?;
        let schema = schema_field.kind.graphql_type_name();
        field_parameters(schema)?;
        types.insert(key.clone(), schema.to_owned());
    }
    Ok(types)
}

pub(super) fn resolve_fill_to_value(
    call: &gents_loop::tool::ToolCallEnvelope,
    field_name: &str,
    fill: &WriteToolFieldFill,
    schema: &str,
    required: bool,
) -> Result<Option<Value>> {
    match fill {
        WriteToolFieldFill::Literal(literal) => Ok(Some(literal.clone())),
        WriteToolFieldFill::Correlation => {
            let text = if required {
                fill.resolve_non_empty(call, field_name)?
            } else {
                match fill.resolve_optional(call, field_name)? {
                    Some(text) if !text.trim().is_empty() => text,
                    _ => return Ok(None),
                }
            };
            Ok(Some(Value::String(text)))
        }
        WriteToolFieldFill::SourceField(_) => {
            let text = if required {
                fill.resolve_non_empty(call, field_name)?
            } else {
                match fill.resolve_optional(call, field_name)? {
                    Some(text) if !text.trim().is_empty() => text,
                    _ => return Ok(None),
                }
            };
            input::filled_value(schema, text)
                .with_context(|| format!("invalid field `{field_name}`"))
                .map(Some)
        }
    }
}

pub(super) fn ensure_ux_client_signing_allowed(
    access: &ConfigAccess,
    has_scope: bool,
    fields: &[WriteToolField],
    operation: &str,
) -> Result<()> {
    if !matches!(access, ConfigAccess::Graphql(_)) || !has_scope {
        bail!("UX client signing requires a scoped remote transaction");
    }
    if fields.iter().any(|field| {
        field
            .fill
            .as_ref()
            .is_some_and(WriteToolFieldFill::is_runtime_fill)
    }) {
        bail!("UX client {operation} cannot use runtime-filled fields");
    }
    Ok(())
}

pub(super) async fn lookup_matching_doc_ids(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    collection: &str,
    filter: &str,
) -> Result<Vec<String>> {
    let response = txn
        .execute(&format!(
            "{{ {collection}(filter: {filter}, limit: 2) {{ _docID }} }}"
        ))
        .await?;
    response["data"][collection]
        .as_array()
        .context("DefraDB returned no collection result")?
        .iter()
        .map(|row| {
            row["_docID"]
                .as_str()
                .map(str::to_owned)
                .context("row has no document ID")
        })
        .collect()
}

#[derive(Clone)]
pub struct BoundedWriteTool {
    access: ConfigAccess,
    decl: WriteToolDecl,
    surface_id: Option<String>,
    surface_scope: Option<gents_documents::DatastoreSurfaceScope>,
    client_schema: Option<String>,
}

impl BoundedWriteTool {
    /// `access` is where the document is written and whose principal
    /// writes it: the embedded node, or a served node's GraphQL endpoint
    /// acting as its DID.
    pub fn new(access: ConfigAccess, decl: WriteToolDecl) -> Self {
        Self {
            access,
            decl,
            surface_id: None,
            surface_scope: None,
            client_schema: None,
        }
    }

    pub fn declared_by(mut self, surface_id: Option<String>) -> Self {
        self.surface_id = surface_id;
        self
    }

    pub fn with_surface_owner(mut self, owner: String) -> Self {
        self.surface_scope = Some(gents_documents::DatastoreSurfaceScope::SelectedAgent(owner));
        self
    }

    pub(crate) fn with_installed_data(
        mut self,
        authority: std::sync::Arc<dyn gents_documents::InstalledDataAuthority>,
    ) -> Self {
        self.surface_scope = Some(gents_documents::DatastoreSurfaceScope::InstalledPack(
            authority,
        ));
        self
    }

    pub(crate) fn with_visible_surface_owner(mut self, owner: String) -> Self {
        self.surface_scope = Some(gents_documents::DatastoreSurfaceScope::VisibleCaller(owner));
        self
    }

    pub(crate) fn with_ux_client_schema(mut self, schema: String) -> Self {
        self.client_schema = Some(schema);
        self
    }

    pub fn is_well_formed(&self) -> bool {
        self.ensure_well_formed().is_ok()
    }

    /// The declaration's own rules, plus the collection's field types when
    /// the embedded node is at hand. A GraphQL endpoint's schema is read
    /// over HTTP at the call, so for it this judges the declaration alone.
    pub fn ensure_well_formed(&self) -> Result<()> {
        self.ensure_declaration()?;
        #[cfg(feature = "embedded-node")]
        if matches!(self.access, ConfigAccess::Local(_)) {
            local_field_types(&self.access, &self.decl.collection, &self.decl.fields, &[])?;
        }
        Ok(())
    }

    fn ensure_declaration(&self) -> Result<()> {
        if self.decl.collection == gents_protocol::row::MAILBOX_COLLECTION {
            bail!(
                "MailboxItem requires the dedicated stamped mailbox tool and cannot use BoundedWriteTool"
            );
        }
        self.decl
            .validate()
            .map_err(|error| anyhow!("invalid bounded write tool declaration: {error}"))
    }

    #[cfg(all(test, feature = "embedded-node"))]
    fn field_types(&self) -> Result<BTreeMap<String, String>> {
        local_field_types(&self.access, &self.decl.collection, &self.decl.fields, &[])
    }

    async fn resolved_field_types(&self) -> Result<BTreeMap<String, String>> {
        resolved_collection_field_types(&self.access, &self.decl.collection, &self.decl.fields, &[])
            .await
    }

    fn build_input(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        args: &Map<String, Value>,
        types: &BTreeMap<String, String>,
    ) -> Result<(String, Map<String, Value>)> {
        self.ensure_declaration()?;

        for key in args.keys() {
            let field = self.decl.fields.iter().find(|field| &field.name == key);
            if field.is_none() {
                bail!(
                    "{}",
                    gents_documents::undeclared_field_refusal(
                        "field",
                        key,
                        &self.decl.tool_name,
                        self.surface_id.as_deref(),
                        &self
                            .decl
                            .fields
                            .iter()
                            .filter(|field| field.fill.is_none())
                            .map(|field| field.name.as_str())
                            .collect::<Vec<_>>(),
                    )
                );
            }
            if let Some(fill) = field.and_then(|field| field.fill.as_ref()) {
                bail!(
                    "{}",
                    gents_documents::runtime_filled_refusal(
                        "field",
                        key,
                        &self.decl.tool_name,
                        self.surface_id.as_deref(),
                        fill,
                    )
                );
            }
        }

        for field in &self.decl.fields {
            input::validate_input(
                &types[&field.name],
                field.required,
                field.fill.is_some(),
                args.get(&field.name),
            )
            .with_context(|| {
                format!(
                    "invalid field `{}` for tool `{}`",
                    field.name, self.decl.tool_name
                )
            })?;
        }

        let mut input_parts = Vec::new();
        let mut normalized_map = Map::new();
        for field in &self.decl.fields {
            let value = match &field.fill {
                None => match args.get(&field.name) {
                    Some(value) => value.clone(),
                    None => continue,
                },
                Some(fill) => {
                    let schema_required = types
                        .get(&field.name)
                        .is_some_and(|schema| schema.ends_with('!'));
                    let is_key_field = self
                        .decl
                        .key_fields
                        .as_deref()
                        .is_some_and(|keys| keys.iter().any(|k| k == &field.name));
                    let required = field.required || schema_required || is_key_field;
                    match resolve_fill_to_value(
                        call,
                        &field.name,
                        fill,
                        &types[&field.name],
                        required,
                    )? {
                        Some(value) => value,
                        None => continue,
                    }
                }
            };
            let (literal, normalized) = input::normalize_and_render(&types[&field.name], &value)
                .with_context(|| format!("invalid field `{}`", field.name))?;
            input_parts.push(format!("{}: {}", field.name, literal));
            normalized_map.insert(field.name.clone(), normalized);
        }

        Ok((format!("{{ {} }}", input_parts.join(", ")), normalized_map))
    }

    fn selection(&self) -> String {
        self.decl
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The filter an upsert finds its document by: each key field equal to
    /// the value this call writes to it.
    fn key_filter(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        keys: &[String],
        args: &Map<String, Value>,
        types: &BTreeMap<String, String>,
    ) -> Result<String> {
        let mut parts = Vec::with_capacity(keys.len());
        for key in keys {
            let field = self
                .decl
                .fields
                .iter()
                .find(|field| &field.name == key)
                .with_context(|| format!("key field `{key}` is not declared"))?;
            let value = match &field.fill {
                None => args.get(key).filter(|value| !value.is_null()).cloned(),
                Some(fill) => resolve_fill_to_value(call, key, fill, &types[key], true)?,
            }
            .ok_or_else(|| {
                anyhow!(
                    "tool `{}` finds its document by {}; give `{key}` a value",
                    self.decl.tool_name,
                    keys.join(", ")
                )
            })?;
            parts.push(format!(
                "{key}: {{_eq: {}}}",
                input::literal(&types[key], &value)?
            ));
        }
        Ok(format!("{{ {} }}", parts.join(", ")))
    }

    /// The document an upsert updates: none when no document has the key
    /// values, the one that has them when `writer` signed every version of it,
    /// and a refusal otherwise.
    async fn upsert_target(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        filter: &str,
        writer: Option<&str>,
    ) -> Result<Option<String>> {
        let collection = &self.decl.collection;
        let ids = lookup_matching_doc_ids(txn, collection, filter).await?;
        match ids.as_slice() {
            [] => Ok(None),
            [id] => {
                let signers = gents_store::provenance::document_signers(txn, id).await?;
                if !writer.is_some_and(|writer| signers.signed_only_by(writer)) {
                    bail!(
                        "tool `{}` will not update {collection} {id}: {}; an upsert updates only a document its writer signed. For ACP-governed cross-writer updates, declare a kind \"update\" datastore surface tool instead",
                        self.decl.tool_name,
                        if signers.unsigned || signers.writers.is_empty() {
                            "no single identity signed it".to_owned()
                        } else {
                            format!(
                                "it was written by {}",
                                signers.writers.iter().cloned().collect::<Vec<_>>().join(", ")
                            )
                        }
                    );
                }
                Ok(Some(id.clone()))
            }
            _ => bail!(
                "tool `{}` will not update: multiple {collection} documents have these key values; an upsert updates exactly one",
                self.decl.tool_name,
            ),
        }
    }

    async fn execute_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        create: &str,
        input: &str,
        selection: &str,
        variables: &Value,
        key_filter: Option<&str>,
    ) -> Result<(String, Value, bool)> {
        if let Some(scope) = &self.surface_scope {
            let surface = self
                .surface_id
                .as_deref()
                .context("datastore source missing")?;
            scope
                .revalidate(
                    txn,
                    surface,
                    &gents_documents::SurfaceToolDecl::Create(self.decl.clone()),
                )
                .await?;
        }
        let writer = if self.client_schema.is_some() {
            txn.client_held_signer_did()
        } else {
            txn.actor_did()
        };
        let target = match key_filter {
            Some(filter) => self.upsert_target(txn, filter, writer).await?,
            None => None,
        };
        let collection = &self.decl.collection;
        let response = match (&self.client_schema, &target) {
            (Some(schema), None) => {
                let document = format!(
                    "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID {selection} }} }}"
                );
                txn.execute_client_signed_create(&document, variables, schema)
                    .await?
            }
            (Some(schema), Some(doc_id)) => {
                let document = format!(
                    "mutation($input: {collection}MutationInputArg!) {{ update_{collection}(docID: \"{}\", input: $input) {{ _docID {selection} }} }}",
                    gents_store::graphql::escape_graphql_string(doc_id)
                );
                txn.execute_client_signed_update(&document, variables, schema)
                    .await?
            }
            (None, None) => txn.execute(create).await?,
            (None, Some(doc_id)) => {
                txn.execute(&format!(
                    "mutation {{ update_{collection}(docID: \"{}\", input: {input}) {{ _docID {selection} }} }}",
                    gents_store::graphql::escape_graphql_string(doc_id)
                ))
                .await?
            }
        };
        let updated = target.is_some();
        let (doc_id, document) = written_document(&response, collection, updated)?;
        Ok((doc_id, document, updated))
    }
}

impl gents_loop::tool::Tool for BoundedWriteTool {
    const NAME: &'static str = PLACEHOLDER_TOOL_NAME;

    type Error = DefraWriteError;
    type Args = BoundedWriteParams;
    type Output = String;

    fn name(&self) -> String {
        self.decl.tool_name.clone()
    }

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let mut properties = Map::new();
        let mut required = Vec::new();
        let types = match self.resolved_field_types().await {
            Ok(types) => types,
            Err(error) => {
                tracing::error!(tool = %self.decl.tool_name, %error, "bounded writer schema unavailable");
                return ToolDefinition {
                    name: self.decl.tool_name.clone(),
                    description: "Unavailable: collection schema could not be resolved.".into(),
                    parameters: json!({"type":"object", "properties":{}, "additionalProperties":false}),
                };
            }
        };
        for field in &self.decl.fields {
            if field.fill.is_some() {
                continue;
            }
            properties.insert(
                field.name.clone(),
                field_parameters(&types[&field.name])
                    .expect("field_types validates supported schemas"),
            );
            if field.required {
                required.push(Value::String(field.name.clone()));
            }
        }

        ToolDefinition {
            name: self.decl.tool_name.clone(),
            description: match &self.decl.key_fields {
                Some(keys) => format!(
                    "Creates the {collection} record whose {keys} equal the input's, or updates it when you wrote it; this can trigger automation watching that collection. {description}",
                    collection = self.decl.collection,
                    keys = keys.join(", "),
                    description = self.decl.description
                ),
                None => format!(
                    "Creates a new {} record; this can trigger automation watching that collection. {}",
                    self.decl.collection, self.decl.description
                ),
            },
            parameters: json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        self.ensure_declaration()?;
        let types = self.resolved_field_types().await?;
        let (input, normalized_map) = self.build_input(call, &args.0, &types)?;
        let key_filter = self
            .decl
            .key_fields
            .as_deref()
            .map(|keys| self.key_filter(call, keys, &args.0, &types))
            .transpose()?;
        if self.client_schema.is_some() {
            ensure_ux_client_signing_allowed(
                &self.access,
                self.surface_scope.is_some(),
                &self.decl.fields,
                "writes",
            )?;
        }
        let variables = json!({"input": normalized_map});
        let collection = &self.decl.collection;
        let selection = self.selection();
        let create =
            format!("mutation {{ add_{collection}(input: {input}) {{ _docID {selection} }} }}");

        let (doc_id, document, updated) = if self.client_schema.is_some() {
            self.access
                .transact_signed_conflict_rebuild_with_finality("tool.defra_write", |txn| {
                    let create = &create;
                    let input = &input;
                    let selection = &selection;
                    let variables = &variables;
                    let key_filter = key_filter.as_deref();
                    Box::pin(async move {
                        self.execute_in_txn(txn, create, input, selection, variables, key_filter)
                            .await
                    })
                })
                .await
                .map_err(|failure| DefraWriteError {
                    error: explain_write_error(collection, failure.error),
                    unconfirmed: failure.unconfirmed,
                })?
        } else if self.surface_scope.is_some() || key_filter.is_some() {
            self.access
                .transact_write("tool.defra_write", |txn| {
                    let create = &create;
                    let input = &input;
                    let selection = &selection;
                    let variables = &variables;
                    let key_filter = key_filter.as_deref();
                    Box::pin(async move {
                        self.execute_in_txn(txn, create, input, selection, variables, key_filter)
                            .await
                    })
                })
                .await
                .map_err(|error| explain_write_error(collection, error))?
        } else {
            let response = self
                .access
                .write("tool.defra_write", &create)
                .await
                .map_err(|error| explain_write_error(collection, anyhow::Error::from(error)))?;
            let (doc_id, document) = written_document(&response, collection, false)?;
            (doc_id, document, false)
        };

        let mut output =
            json!({"collection": collection, "document_id": doc_id, "document": document});
        let mut order = vec!["document", "document_id", "collection"];
        if self.decl.key_fields.is_some() {
            output["written"] = json!(if updated { "updated" } else { "created" });
            order.insert(0, "written");
        }
        Ok(crate::session::output_render::render(&output, &order)?)
    }
}

pub fn tombstone_recreate_guidance(collection: &str, doc_id: &str) -> String {
    format!(
        "cannot recreate deleted document {doc_id} in {collection}: DefraDB permanently tombstones deleted content-addressed _docIDs (derived from initial field values). Vary at least one field value to create a new document, or update an existing document in place instead of deleting and recreating identical content"
    )
}

fn explain_write_error(collection: &str, error: anyhow::Error) -> anyhow::Error {
    if let Some(doc_id) = gents_store::config_client::deleted_document_id_in(error.as_ref()) {
        let guidance = tombstone_recreate_guidance(collection, doc_id);
        return error.context(guidance);
    }
    error
}

/// The one document a create or an update returned, with its ID, or `None`
/// when the mutation returned 0 documents.
pub(super) fn written_document_optional(
    response: &Value,
    collection: &str,
    updated: bool,
) -> Result<Option<(String, Value)>> {
    let field = if updated {
        format!("update_{collection}")
    } else {
        format!("add_{collection}")
    };
    let rows = gents_store::graphql::mutation_documents(response, &field)?.unwrap_or_default();
    let document = match rows {
        [] => return Ok(None),
        [document] => document,
        _ => {
            bail!(
                "write of {collection} returned {} documents, not one",
                rows.len()
            );
        }
    };
    let doc_id = document["_docID"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .with_context(|| format!("write of {collection} returned no document ID"))?;
    Ok(Some((doc_id.to_owned(), document.clone())))
}

/// The one document a create or an update returned, with its ID.
fn written_document(response: &Value, collection: &str, updated: bool) -> Result<(String, Value)> {
    written_document_optional(response, collection, updated)?
        .ok_or_else(|| anyhow!("write of {collection} returned 0 documents, not one"))
}

pub async fn load_caller_datastore(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> Option<gents_documents::DatastoreTools> {
    let node_did = node_did.to_owned();
    let agent_did = agent_did.to_owned();
    access
        .transact_readonly("caller.write_grant", move |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move {
                gents_documents::load_agent_context_and_tools_in_txn(txn, &node_did, &agent_did)
                    .await
            })
        })
        .await
        .ok()
        .and_then(|(_, tools)| tools)
        .map(|tools| tools.datastore.unwrap_or_default())
}

/// How an agent comes to write application collection(s) through `db mutate`,
/// whose grant is the exact names in its Tools' `datastore.write_collections`.
/// `datastore.write_collections` is operator-managed and cannot be self-widened,
/// so guidance never emits a self-grant `config tools update` call.
pub fn write_grant_guidance(
    datastore: Option<&gents_documents::DatastoreTools>,
    collections: &[String],
    effective_writable: bool,
) -> Value {
    let names = collections.join(", ");
    let target_desc = if collections.is_empty() {
        "that collection"
    } else {
        names.as_str()
    };
    let granted = |name: &String| {
        datastore
            .and_then(|group| group.write_collections.as_ref())
            .is_some_and(|granted| granted.contains(name))
    };
    if !collections.is_empty() && collections.iter().all(granted) {
        if effective_writable {
            return json!({
                "writable": true,
                "how": format!("Your Tools already grant db mutate for {names}."),
            });
        }
        return json!({
            "writable": false,
            "how": format!("Your saved Tools already list {names} in datastore.write_collections, so db mutate was granted earlier in this script or is narrowed by the runtime policy for this request. If you updated Tools earlier in this script, return and call db mutate on your next top-level tool call (or inspect config [\"tools\",\"get\"])."),
        });
    }
    json!({
        "writable": false,
        "how": format!(
            "Writes go through db mutate, which takes the exact collection names in your Tools' datastore.write_collections; {target_desc} is not granted there. datastore.write_collections is operator-managed and cannot be self-widened; ask the node's User (or an agent that already holds {target_desc} in datastore.write_collections) to add it to your Tools."
        ),
    })
}

#[cfg(test)]
mod tests;
