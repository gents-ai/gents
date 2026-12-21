use anyhow::{anyhow, bail, Context, Result};
use gents_loop::tool::ToolDefinition;
use serde_json::{json, Map, Value};

use gents_documents::{UpdateToolDecl, WriteToolFieldFill, DOC_ID_ARG};
use gents_store::config_client::ConfigAccess;

use super::{field_parameters, input, written_document, DefraWriteError};

const PLACEHOLDER_UPDATE_TOOL_NAME: &str = "defra_update";

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(transparent)]
pub struct BoundedUpdateParams(pub Map<String, Value>);

#[derive(Clone)]
pub struct BoundedUpdateTool {
    access: ConfigAccess,
    decl: UpdateToolDecl,
    surface_id: Option<String>,
    surface_scope: Option<gents_documents::DatastoreSurfaceScope>,
    client_schema: Option<String>,
}

impl BoundedUpdateTool {
    pub fn new(access: ConfigAccess, decl: UpdateToolDecl) -> Self {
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

    pub fn ensure_well_formed(&self) -> Result<()> {
        self.ensure_declaration()?;
        #[cfg(feature = "embedded-node")]
        if matches!(self.access, ConfigAccess::Local(_)) {
            self.field_types()?;
        }
        Ok(())
    }

    fn ensure_declaration(&self) -> Result<()> {
        self.decl
            .validate()
            .map_err(|error| anyhow!("invalid bounded update tool declaration: {error}"))
    }

    #[cfg(feature = "embedded-node")]
    fn field_types(&self) -> Result<std::collections::BTreeMap<String, String>> {
        let ConfigAccess::Local(local) = &self.access else {
            bail!(
                "collection `{}` is read over HTTP at the call",
                self.decl.collection
            );
        };
        let collection = local
            .node()
            .get_collection(&self.decl.collection)?
            .ok_or_else(|| anyhow!("collection `{}` is not available", self.decl.collection))?;
        self.field_types_of(&collection)
    }

    async fn resolved_field_types(&self) -> Result<std::collections::BTreeMap<String, String>> {
        #[cfg(feature = "embedded-node")]
        if matches!(self.access, ConfigAccess::Local(_)) {
            return self.field_types();
        }
        let version = self
            .access
            .collection_version(&self.decl.collection)
            .await?
            .ok_or_else(|| anyhow!("collection `{}` is not available", self.decl.collection))?;
        let collection: ::schema::CollectionVersion = serde_json::from_value(version)
            .with_context(|| format!("decoding the `{}` schema", self.decl.collection))?;
        self.field_types_of(&collection)
    }

    fn field_types_of(
        &self,
        collection: &::schema::CollectionVersion,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let mut types = std::collections::BTreeMap::new();
        for field in &self.decl.fields {
            let schema_field = collection
                .fields
                .iter()
                .find(|f| f.name == field.name)
                .ok_or_else(|| {
                    anyhow!(
                        "field `{}` is absent from `{}`",
                        field.name,
                        self.decl.collection
                    )
                })?;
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
        for key in self.decl.effective_key_fields() {
            if types.contains_key(key) {
                continue;
            }
            let schema_field = collection
                .fields
                .iter()
                .find(|f| f.name == *key)
                .ok_or_else(|| {
                    anyhow!(
                        "key field `{key}` is absent from `{}`",
                        self.decl.collection
                    )
                })?;
            let schema = schema_field.kind.graphql_type_name();
            field_parameters(schema)?;
            types.insert(key.clone(), schema.to_owned());
        }
        Ok(types)
    }

    fn exposed_arg_names(&self) -> Vec<&str> {
        let mut names = Vec::new();
        if self.decl.targets_by_doc_id() {
            names.push(DOC_ID_ARG);
        } else {
            for key in self.decl.effective_key_fields() {
                let filled = self
                    .decl
                    .fields
                    .iter()
                    .find(|field| field.name == *key)
                    .is_some_and(|field| field.fill.is_some());
                if !filled {
                    names.push(key.as_str());
                }
            }
        }
        for field in self.decl.writable_fields() {
            if field.fill.is_none() {
                names.push(field.name.as_str());
            }
        }
        names
    }

    fn validate_caller_args(&self, args: &Map<String, Value>) -> Result<()> {
        for key in args.keys() {
            if let Some(fill) = self
                .decl
                .fields
                .iter()
                .find(|field| &field.name == key)
                .and_then(|field| field.fill.as_ref())
            {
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
        let allowed = self.exposed_arg_names();
        for key in args.keys() {
            if !allowed.iter().any(|name| name == key) {
                bail!(
                    "{}",
                    gents_documents::undeclared_field_refusal(
                        "field",
                        key,
                        &self.decl.tool_name,
                        self.surface_id.as_deref(),
                        &allowed,
                    )
                );
            }
        }
        Ok(())
    }

    fn resolve_target_spec(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        args: &Map<String, Value>,
        types: &std::collections::BTreeMap<String, String>,
    ) -> Result<UpdateTarget> {
        if self.decl.targets_by_doc_id() {
            let doc_id = args
                .get(DOC_ID_ARG)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    anyhow!(
                        "tool `{}` requires a non-empty `{DOC_ID_ARG}` string identifying the document to update",
                        self.decl.tool_name
                    )
                })?;
            return Ok(UpdateTarget::DocId(doc_id.to_owned()));
        }

        let keys = self.decl.effective_key_fields();
        let mut parts = Vec::with_capacity(keys.len());
        for key in keys {
            let field_fill = self
                .decl
                .fields
                .iter()
                .find(|field| field.name == *key)
                .and_then(|field| field.fill.as_ref());
            let value = match field_fill {
                None => args
                    .get(key)
                    .filter(|value| !value.is_null())
                    .cloned()
                    .ok_or_else(|| {
                        anyhow!(
                            "tool `{}` finds its document by {}; give `{key}` a value",
                            self.decl.tool_name,
                            keys.join(", ")
                        )
                    })?,
                Some(WriteToolFieldFill::Literal(literal)) => literal.clone(),
                Some(fill) => {
                    let resolved = fill.resolve_non_empty(call, key)?;
                    match fill {
                        WriteToolFieldFill::Correlation => Value::String(resolved),
                        WriteToolFieldFill::SourceField(_) => {
                            input::filled_value(&types[key], resolved)
                                .with_context(|| format!("invalid key field `{key}`"))?
                        }
                        WriteToolFieldFill::Literal(_) => unreachable!("handled above"),
                    }
                }
            };
            let literal = input::literal(&types[key], &value)
                .with_context(|| format!("invalid key field `{key}`"))?;
            parts.push(format!("{key}: {{_eq: {literal}}}"));
        }
        Ok(UpdateTarget::KeyFilter(format!(
            "{{ {} }}",
            parts.join(", ")
        )))
    }

    fn build_update_input(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        args: &Map<String, Value>,
        types: &std::collections::BTreeMap<String, String>,
    ) -> Result<(String, Map<String, Value>)> {
        for field in self.decl.writable_fields() {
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
        let mut resolved_map = Map::new();
        for field in self.decl.writable_fields() {
            let filled;
            let value = match &field.fill {
                None => {
                    let Some(value) = args.get(&field.name) else {
                        continue;
                    };
                    value
                }
                Some(WriteToolFieldFill::Literal(literal)) => literal,
                Some(fill) => {
                    let value = if field.required {
                        fill.resolve_non_empty(call, &field.name)?
                    } else {
                        match fill.resolve_optional(call, &field.name)? {
                            Some(value) if !value.trim().is_empty() => value,
                            _ => continue,
                        }
                    };
                    filled = match fill {
                        WriteToolFieldFill::Correlation => Value::String(value),
                        WriteToolFieldFill::SourceField(_) => {
                            input::filled_value(&types[&field.name], value)
                                .with_context(|| format!("invalid field `{}`", field.name))?
                        }
                        WriteToolFieldFill::Literal(_) => unreachable!("handled above"),
                    };
                    &filled
                }
            };
            let literal = input::literal(&types[&field.name], value)
                .with_context(|| format!("invalid field `{}`", field.name))?;
            input_parts.push(format!("{}: {}", field.name, literal));
            resolved_map.insert(field.name.clone(), value.clone());
        }

        if input_parts.is_empty() {
            bail!(
                "tool `{}` update requires at least one writable field value",
                self.decl.tool_name
            );
        }

        Ok((format!("{{ {} }}", input_parts.join(", ")), resolved_map))
    }

    fn selection(&self) -> String {
        let mut names = Vec::new();
        for key in self.decl.effective_key_fields() {
            if !names.contains(&key.as_str()) {
                names.push(key.as_str());
            }
        }
        for field in &self.decl.fields {
            if !names.contains(&field.name.as_str()) {
                names.push(field.name.as_str());
            }
        }
        names.join(" ")
    }

    async fn resolve_key_target(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        filter: &str,
    ) -> Result<String> {
        let collection = &self.decl.collection;
        let response = txn
            .execute(&format!(
                "{{ {collection}(filter: {filter}) {{ _docID }} }}"
            ))
            .await?;
        let ids = response["data"][collection]
            .as_array()
            .context("DefraDB returned no collection result")?
            .iter()
            .map(|row| row["_docID"].as_str().context("row has no document ID"))
            .collect::<Result<Vec<_>>>()?;
        match ids.as_slice() {
            [] => bail!(
                "tool `{}` found no {collection} document matching {}; an update modifies an existing document and never creates one",
                self.decl.tool_name,
                self.decl.effective_key_fields().join(", ")
            ),
            [id] => Ok((*id).to_owned()),
            many => bail!(
                "tool `{}` will not update: {} {collection} documents have these key values; an update modifies exactly one",
                self.decl.tool_name,
                many.len()
            ),
        }
    }
}

enum UpdateTarget {
    DocId(String),
    KeyFilter(String),
}

impl gents_loop::tool::Tool for BoundedUpdateTool {
    const NAME: &'static str = PLACEHOLDER_UPDATE_TOOL_NAME;

    type Error = DefraWriteError;
    type Args = BoundedUpdateParams;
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
                tracing::error!(tool = %self.decl.tool_name, %error, "bounded updater schema unavailable");
                return ToolDefinition {
                    name: self.decl.tool_name.clone(),
                    description: "Unavailable: collection schema could not be resolved.".into(),
                    parameters: json!({"type":"object", "properties":{}, "additionalProperties":false}),
                };
            }
        };

        if self.decl.targets_by_doc_id() {
            properties.insert(
                DOC_ID_ARG.to_owned(),
                json!({
                    "type": "string",
                    "description": "Document ID (_docID) of the existing record to update."
                }),
            );
            required.push(Value::String(DOC_ID_ARG.to_owned()));
        } else {
            for key in self.decl.effective_key_fields() {
                let filled = self
                    .decl
                    .fields
                    .iter()
                    .find(|field| field.name == *key)
                    .is_some_and(|field| field.fill.is_some());
                if filled {
                    continue;
                }
                properties.insert(
                    key.clone(),
                    field_parameters(&types[key]).expect("field_types validates supported schemas"),
                );
                required.push(Value::String(key.clone()));
            }
        }

        for field in self.decl.writable_fields() {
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

        let target_desc = if self.decl.targets_by_doc_id() {
            format!("identified by {DOC_ID_ARG}")
        } else {
            format!(
                "whose {} equal the input's",
                self.decl.effective_key_fields().join(", ")
            )
        };
        ToolDefinition {
            name: self.decl.tool_name.clone(),
            description: format!(
                "Updates one existing {collection} record {target_desc}, governed by DefraDB ACP (never creates or deletes). {description}",
                collection = self.decl.collection,
                description = self.decl.description,
            ),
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
        self.validate_caller_args(&args.0)?;
        let target = self.resolve_target_spec(call, &args.0, &types)?;
        let (input, resolved_map) = self.build_update_input(call, &args.0, &types)?;
        if self.client_schema.is_some() {
            if !matches!(self.access, ConfigAccess::Graphql(_)) || self.surface_scope.is_none() {
                return Err(
                    anyhow!("UX client signing requires a scoped remote transaction").into(),
                );
            }
            if self.decl.fields.iter().any(|field| {
                field
                    .fill
                    .as_ref()
                    .is_some_and(WriteToolFieldFill::is_runtime_fill)
            }) {
                return Err(anyhow!("UX client updates cannot use runtime-filled fields").into());
            }
        }
        let variables = json!({"input": resolved_map});
        let collection = &self.decl.collection;
        let selection = self.selection();

        let resp = self
            .access
            .transact_write("tool.defra_update", |txn| {
                let target = &target;
                let input = &input;
                let selection = &selection;
                let variables = &variables;
                Box::pin(async move {
                    if let Some(scope) = &self.surface_scope {
                        let surface = self
                            .surface_id
                            .as_deref()
                            .context("datastore source missing")?;
                        scope
                            .revalidate(
                                txn,
                                surface,
                                &gents_documents::SurfaceToolDecl::Update(self.decl.clone()),
                            )
                            .await?;
                    }
                    let doc_id = match target {
                        UpdateTarget::DocId(id) => id.clone(),
                        UpdateTarget::KeyFilter(filter) => {
                            self.resolve_key_target(txn, filter).await?
                        }
                    };
                    let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
                    let response = match &self.client_schema {
                        Some(schema) => {
                            let document = format!(
                                "mutation($input: {collection}MutationInputArg!) {{ update_{collection}(docID: \"{escaped}\", input: $input) {{ _docID {selection} }} }}"
                            );
                            txn.execute_client_signed_update(&document, variables, schema)
                                .await?
                        }
                        None => {
                            txn.execute(&format!(
                                "mutation {{ update_{collection}(docID: \"{escaped}\", input: {input}) {{ _docID {selection} }} }}"
                            ))
                            .await?
                        }
                    };
                    let rows = gents_store::graphql::mutation_documents(
                        &response,
                        &format!("update_{collection}"),
                    )?
                    .unwrap_or_default();
                    if rows.is_empty() {
                        bail!(
                            "tool `{}` found no updatable {collection} document with {DOC_ID_ARG} {doc_id:?}; an update modifies an existing document and never creates one",
                            self.decl.tool_name
                        );
                    }
                    written_document(&response, collection, true)?;
                    Ok::<_, anyhow::Error>(response)
                })
            })
            .await?;

        let (doc_id, document) = written_document(&resp, collection, true)?;
        let output = json!({
            "written": "updated",
            "collection": collection,
            "document_id": doc_id,
            "document": document,
        });
        Ok(crate::session::output_render::render(
            &output,
            &["written", "document", "document_id", "collection"],
        )?)
    }
}
