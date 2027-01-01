use anyhow::{anyhow, bail, Context, Result};
use gents_loop::tool::ToolDefinition;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use gents_documents::{DeleteToolDecl, DOC_ID_ARG};
use gents_store::config_client::ConfigAccess;

use super::{
    ensure_ux_client_signing_allowed, field_parameters, input, lookup_matching_doc_ids,
    resolve_fill_to_value, resolved_collection_field_types, DefraWriteError,
};

const PLACEHOLDER_DELETE_TOOL_NAME: &str = "defra_delete";

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(transparent)]
pub struct BoundedDeleteParams(pub Map<String, Value>);

#[derive(Clone)]
pub struct BoundedDeleteTool {
    access: ConfigAccess,
    decl: DeleteToolDecl,
    surface_id: Option<String>,
    surface_scope: Option<gents_documents::DatastoreSurfaceScope>,
    client_schema: Option<String>,
}

impl BoundedDeleteTool {
    pub fn new(access: ConfigAccess, decl: DeleteToolDecl) -> Self {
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

    pub(crate) fn with_visible_page_owner(mut self, owner: String, page_id: String) -> Self {
        self.surface_scope =
            Some(gents_documents::DatastoreSurfaceScope::VisiblePage { owner, page_id });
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
            .map_err(|error| anyhow!("invalid bounded delete tool declaration: {error}"))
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
        if self.decl.targets_by_doc_id() {
            return vec![DOC_ID_ARG];
        }
        self.decl
            .effective_key_fields()
            .iter()
            .filter(|key| self.key_fill(key).is_none())
            .map(String::as_str)
            .collect()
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
                        "delete",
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

    fn validate_caller_targets(
        &self,
        args: &Map<String, Value>,
        types: &BTreeMap<String, String>,
    ) -> Result<()> {
        if self.decl.targets_by_doc_id() {
            args.get(DOC_ID_ARG)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    anyhow!(
                        "tool `{}` requires a non-empty `{DOC_ID_ARG}` string identifying the document to delete",
                        self.decl.tool_name
                    )
                })?;
            return Ok(());
        }
        let keys = self.decl.effective_key_fields();
        for key in keys {
            if self.key_fill(key).is_some() {
                continue;
            }
            let Some(value) = args.get(key).filter(|value| !value.is_null()) else {
                bail!(
                    "tool `{}` finds its document by {}; give `{key}` a value",
                    self.decl.tool_name,
                    keys.join(", ")
                );
            };
            let normalized = input::normalize_value(&types[key], value).with_context(|| {
                format!(
                    "invalid key field `{key}` for tool `{}`",
                    self.decl.tool_name
                )
            })?;
            if normalized.is_null() {
                bail!(
                    "invalid key field `{key}` for tool `{}`: key values cannot be empty or null",
                    self.decl.tool_name
                );
            }
        }
        Ok(())
    }

    fn resolve_target_spec(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        args: &Map<String, Value>,
        types: &BTreeMap<String, String>,
    ) -> Result<DeleteTarget> {
        if self.decl.targets_by_doc_id() {
            let doc_id = args
                .get(DOC_ID_ARG)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .expect("caller target validated above");
            return Ok(DeleteTarget::DocId(doc_id.to_owned()));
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
            let (literal, normalized) = input::normalize_and_render(&types[key], &value)
                .with_context(|| format!("invalid key field `{key}`"))?;
            anyhow::ensure!(
                !normalized.is_null(),
                "invalid key field `{key}`: key values cannot be empty or null"
            );
            parts.push(format!("{key}: {{_eq: {literal}}}"));
        }
        Ok(DeleteTarget::KeyFilter(format!(
            "{{ {} }}",
            parts.join(", ")
        )))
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
                "tool `{}` found no {collection} document matching {}",
                self.decl.tool_name,
                self.decl.effective_key_fields().join(", ")
            ),
            [id] => Ok(id.clone()),
            _ => bail!(
                "tool `{}` will not delete: multiple {collection} documents have these key values; a delete removes at most one",
                self.decl.tool_name,
            ),
        }
    }

    async fn execute_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        target: &DeleteTarget,
    ) -> Result<String> {
        if let Some(scope) = &self.surface_scope {
            let surface = self
                .surface_id
                .as_deref()
                .context("datastore source missing")?;
            scope
                .revalidate(
                    txn,
                    surface,
                    &gents_documents::SurfaceToolDecl::Delete(self.decl.clone()),
                )
                .await?;
        }
        let doc_id = match target {
            DeleteTarget::DocId(id) => id.clone(),
            DeleteTarget::KeyFilter(filter) => self.resolve_key_target(txn, filter).await?,
        };
        let collection = &self.decl.collection;
        if let Some(schema) = &self.client_schema {
            txn.delete_document_with_schema(collection, &doc_id, schema)
                .await?;
            return Ok(doc_id);
        }
        let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
        let response = txn
            .execute(&format!(
                "mutation {{ delete_{collection}(docID: \"{escaped}\") {{ _docID }} }}"
            ))
            .await?;
        let field = format!("delete_{collection}");
        let rows = gents_store::graphql::mutation_documents(&response, &field)?.unwrap_or_default();
        match rows {
            [] => bail!(
                "tool `{}` found no deletable {collection} document with {DOC_ID_ARG} {doc_id:?}",
                self.decl.tool_name
            ),
            [document] => {
                let deleted_id = document["_docID"]
                    .as_str()
                    .filter(|id| !id.trim().is_empty())
                    .with_context(|| format!("delete of {collection} returned no document ID"))?;
                anyhow::ensure!(
                    deleted_id == doc_id,
                    "delete of {collection} affected {deleted_id:?}, expected {doc_id:?}"
                );
                Ok(deleted_id.to_owned())
            }
            _ => bail!(
                "delete of {collection} affected {} documents, not one",
                rows.len()
            ),
        }
    }
}

enum DeleteTarget {
    DocId(String),
    KeyFilter(String),
}

impl gents_loop::tool::Tool for BoundedDeleteTool {
    const NAME: &'static str = PLACEHOLDER_DELETE_TOOL_NAME;

    type Error = DefraWriteError;
    type Args = BoundedDeleteParams;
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
                tracing::error!(tool = %self.decl.tool_name, %error, "bounded deleter schema unavailable");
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
                    "description": "Document ID (_docID) of the existing record to delete."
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
                "Deletes at most one existing {collection} record {target_desc}, governed by DefraDB ACP. {description}",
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
        self.validate_caller_targets(&args.0, &types)?;
        let target = self.resolve_target_spec(call, &args.0, &types)?;
        if self.client_schema.is_some() {
            ensure_ux_client_signing_allowed(
                &self.access,
                self.surface_scope.is_some(),
                &self.decl.fields,
                "deletes",
            )?;
        }
        let collection = &self.decl.collection;

        let doc_id = if self.client_schema.is_some() {
            self.access
                .transact_signed_conflict_rebuild("tool.defra_delete", |txn| {
                    let target = &target;
                    Box::pin(async move { self.execute_in_txn(txn, target).await })
                })
                .await?
        } else {
            self.access
                .transact_write("tool.defra_delete", |txn| {
                    let target = &target;
                    Box::pin(async move { self.execute_in_txn(txn, target).await })
                })
                .await?
        };

        let output = json!({
            "deleted": true,
            "collection": collection,
            "document_id": doc_id,
        });
        Ok(crate::session::output_render::render(
            &output,
            &["deleted", "document_id", "collection"],
        )?)
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        crate::defra_tools::into_datastore_tool_error(error, DefraWriteError::inner)
    }
}
