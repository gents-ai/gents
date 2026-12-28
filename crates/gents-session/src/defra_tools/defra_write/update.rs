use anyhow::{anyhow, bail, Context, Result};
use gents_loop::tool::ToolDefinition;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use gents_documents::{UpdateToolDecl, DOC_ID_ARG};
use gents_store::config_client::ConfigAccess;

use super::{
    ensure_ux_client_signing_allowed, field_parameters, input, lookup_matching_doc_ids,
    resolve_fill_to_value, resolved_collection_field_types, written_document_optional,
    DefraWriteError,
};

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
            super::local_field_types(
                &self.access,
                &self.decl.collection,
                &self.decl.fields,
                self.decl.effective_key_fields(),
            )?;
        }
        Ok(())
    }

    fn ensure_declaration(&self) -> Result<()> {
        self.decl
            .validate()
            .map_err(|error| anyhow!("invalid bounded update tool declaration: {error}"))
    }

    async fn resolved_field_types(&self) -> Result<BTreeMap<String, String>> {
        resolved_collection_field_types(
            &self.access,
            &self.decl.collection,
            &self.decl.fields,
            self.decl.effective_key_fields(),
        )
        .await
    }

    fn key_fill(&self, key: &str) -> Option<&gents_documents::WriteToolFieldFill> {
        self.decl
            .fields
            .iter()
            .find(|field| field.name == key)
            .and_then(|field| field.fill.as_ref())
    }

    fn exposed_arg_names(&self) -> Vec<&str> {
        let mut names = Vec::new();
        if self.decl.targets_by_doc_id() {
            names.push(DOC_ID_ARG);
        } else {
            for key in self.decl.effective_key_fields() {
                if self.key_fill(key).is_none() {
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
            if let Some(fill) = self.key_fill(key) {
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
                        "update",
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

    fn validate_caller_targets(&self, args: &Map<String, Value>) -> Result<()> {
        if self.decl.targets_by_doc_id() {
            args.get(DOC_ID_ARG)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    anyhow!(
                        "tool `{}` requires a non-empty `{DOC_ID_ARG}` string identifying the document to update",
                        self.decl.tool_name
                    )
                })?;
            return Ok(());
        }
        let keys = self.decl.effective_key_fields();
        for key in keys {
            if self.key_fill(key).is_none()
                && args.get(key).filter(|value| !value.is_null()).is_none()
            {
                bail!(
                    "tool `{}` finds its document by {}; give `{key}` a value",
                    self.decl.tool_name,
                    keys.join(", ")
                );
            }
        }
        Ok(())
    }

    fn validate_writable_caller_args(
        &self,
        args: &Map<String, Value>,
        types: &BTreeMap<String, String>,
    ) -> Result<()> {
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
        Ok(())
    }

    fn resolve_target_spec(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        args: &Map<String, Value>,
        types: &BTreeMap<String, String>,
    ) -> Result<UpdateTarget> {
        if self.decl.targets_by_doc_id() {
            let doc_id = args
                .get(DOC_ID_ARG)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .expect("caller target validated above");
            return Ok(UpdateTarget::DocId(doc_id.to_owned()));
        }

        let keys = self.decl.effective_key_fields();
        let mut parts = Vec::with_capacity(keys.len());
        for key in keys {
            let value = match self.key_fill(key) {
                None => args
                    .get(key)
                    .filter(|value| !value.is_null())
                    .cloned()
                    .expect("caller key validated above"),
                Some(fill) => resolve_fill_to_value(call, key, fill, &types[key], true)?
                    .expect("required fill returns a value"),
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
        types: &BTreeMap<String, String>,
    ) -> Result<(String, Map<String, Value>)> {
        let mut input_parts = Vec::new();
        let mut normalized_map = Map::new();
        for field in self.decl.writable_fields() {
            let value = match &field.fill {
                None => match args.get(&field.name) {
                    Some(value) => value.clone(),
                    None => continue,
                },
                Some(fill) => match resolve_fill_to_value(
                    call,
                    &field.name,
                    fill,
                    &types[&field.name],
                    field.required,
                )? {
                    Some(value) => value,
                    None => continue,
                },
            };
            let (literal, normalized) = input::normalize_and_render(&types[&field.name], &value)
                .with_context(|| format!("invalid field `{}`", field.name))?;
            input_parts.push(format!("{}: {}", field.name, literal));
            normalized_map.insert(field.name.clone(), normalized);
        }

        if input_parts.is_empty() {
            bail!(
                "tool `{}` update requires at least one writable field value",
                self.decl.tool_name
            );
        }

        Ok((format!("{{ {} }}", input_parts.join(", ")), normalized_map))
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
        let ids = lookup_matching_doc_ids(txn, collection, filter).await?;
        match ids.as_slice() {
            [] => bail!(
                "tool `{}` found no {collection} document matching {}; an update modifies an existing document and never creates one",
                self.decl.tool_name,
                self.decl.effective_key_fields().join(", ")
            ),
            [id] => Ok(id.clone()),
            _ => bail!(
                "tool `{}` will not update: multiple {collection} documents have these key values; an update modifies exactly one",
                self.decl.tool_name,
            ),
        }
    }

    async fn execute_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        target: &UpdateTarget,
        input: &str,
        selection: &str,
        variables: &Value,
    ) -> Result<(String, Value)> {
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
            UpdateTarget::KeyFilter(filter) => self.resolve_key_target(txn, filter).await?,
        };
        let collection = &self.decl.collection;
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
        written_document_optional(&response, collection, true)?.ok_or_else(|| {
            anyhow!(
                "tool `{}` found no updatable {collection} document with {DOC_ID_ARG} {doc_id:?}; an update modifies an existing document and never creates one",
                self.decl.tool_name
            )
        })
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
                if self.key_fill(key).is_some() {
                    continue;
                }
                let non_null_type = format!("{}!", types[key].trim_end_matches('!'));
                properties.insert(
                    key.clone(),
                    field_parameters(&non_null_type)
                        .expect("field_types validates supported schemas"),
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
        self.validate_caller_targets(&args.0)?;
        self.validate_writable_caller_args(&args.0, &types)?;
        let target = self.resolve_target_spec(call, &args.0, &types)?;
        let (input, normalized_map) = self.build_update_input(call, &args.0, &types)?;
        if self.client_schema.is_some() {
            ensure_ux_client_signing_allowed(
                &self.access,
                self.surface_scope.is_some(),
                &self.decl.fields,
                "updates",
            )?;
        }
        let variables = json!({"input": normalized_map});
        let collection = &self.decl.collection;
        let selection = self.selection();

        let (doc_id, document) = if self.client_schema.is_some() {
            self.access
                .transact_signed_conflict_rebuild("tool.defra_update", |txn| {
                    let target = &target;
                    let input = &input;
                    let selection = &selection;
                    let variables = &variables;
                    Box::pin(async move {
                        self.execute_in_txn(txn, target, input, selection, variables)
                            .await
                    })
                })
                .await?
        } else {
            self.access
                .transact_write("tool.defra_update", |txn| {
                    let target = &target;
                    let input = &input;
                    let selection = &selection;
                    let variables = &variables;
                    Box::pin(async move {
                        self.execute_in_txn(txn, target, input, selection, variables)
                            .await
                    })
                })
                .await?
        };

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

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        if let Some(deselected) =
            gents_documents::DeselectedDatastoreTool::in_error(error.0.as_ref())
        {
            return gents_loop::tool::ToolError::ReportedFailure {
                class: gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError,
                text: deselected.recovery_json().to_string(),
            };
        }
        gents_loop::tool::ToolError::ToolCallError(Box::new(error))
    }
}
