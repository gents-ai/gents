use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

use gents_documents::{QueryToolDecl, SIGNER_FIELD};
use gents_loop::tool::{Tool, ToolDefinition};
use gents_store::config_client::ConfigAccess;

use super::query::{self, CollectionScope, DefraQueryParams, MAX_LIMIT};

/// Matches the bound on the `query` tool's `find` operation; deeper pages need
/// a narrower filter to avoid unbounded database work.
pub const MAX_OFFSET: u32 = 100_000;

const PLACEHOLDER_TOOL_NAME: &str = "defra_query_bound";

#[derive(Debug)]
pub struct DefraBoundQueryError(anyhow::Error);

impl std::fmt::Display for DefraBoundQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for DefraBoundQueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.root_cause())
    }
}

impl From<anyhow::Error> for DefraBoundQueryError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(transparent)]
pub struct BoundedQueryParams(pub Map<String, Value>);

#[derive(Clone)]
pub struct BoundedQueryTool {
    access: ConfigAccess,
    decl: QueryToolDecl,
    surface_id: Option<String>,
    surface_scope: Option<gents_documents::DatastoreSurfaceScope>,
    actor: Option<::identity::Did>,
}

impl BoundedQueryTool {
    /// `access` is where the rows are read and whose principal reads
    /// them: the embedded node, or a served node's GraphQL endpoint acting
    /// as its DID.
    pub fn new(access: ConfigAccess, decl: QueryToolDecl) -> Self {
        Self {
            access,
            decl,
            surface_id: None,
            surface_scope: None,
            actor: None,
        }
    }

    /// The ACP actor an embedded read runs as. A GraphQL endpoint already
    /// acts as its own principal, so a tool over one refuses the call
    /// rather than read as a DID it cannot sign for.
    pub fn with_actor(mut self, actor: ::identity::Did) -> Self {
        self.actor = Some(actor);
        self
    }

    pub fn declared_by(mut self, surface_id: Option<String>) -> Self {
        self.surface_id = surface_id;
        self
    }

    pub fn with_surface_owner(mut self, owner: String) -> Self {
        self.surface_scope = Some(gents_documents::DatastoreSurfaceScope::SelectedAgent(owner));
        self
    }

    pub(crate) fn with_data_scope(mut self, scope: gents_documents::DatastoreSurfaceScope) -> Self {
        self.surface_scope = Some(scope);
        self
    }

    pub(crate) fn with_visible_surface_owner(mut self, owner: String) -> Self {
        self.surface_scope = Some(gents_documents::DatastoreSurfaceScope::VisibleCaller(owner));
        self
    }

    pub fn is_well_formed(&self) -> bool {
        self.ensure_well_formed().is_ok()
    }

    pub async fn validate_schema(&self) -> Result<()> {
        self.ensure_well_formed()?;
        let fields = self
            .access
            .collection_fields(&self.decl.collection)
            .await?
            .ok_or_else(|| anyhow!("collection `{}` is not available", self.decl.collection))?;
        for field in self.decl.fields.iter().map(String::as_str).chain(
            self.decl
                .filter_fields
                .iter()
                .map(|field| field.name.as_str()),
        ) {
            if field != SIGNER_FIELD && !fields.contains(field) {
                bail!("field `{field}` is absent from `{}`", self.decl.collection);
            }
        }
        let has_literal_filter = self.decl.filter_fields.iter().any(|field| {
            matches!(
                field.fill,
                Some(gents_documents::WriteToolFieldFill::Literal(_))
            )
        });
        if has_literal_filter {
            let schema = self.collection_schema().await?;
            for field in &self.decl.filter_fields {
                if let Some(gents_documents::WriteToolFieldFill::Literal(literal)) = &field.fill {
                    if field.name == SIGNER_FIELD || field.name == gents_documents::DOC_ID_ARG {
                        ensure!(
                            literal.as_str().is_some_and(|s| !s.trim().is_empty()),
                            "literal filter on `{}` must be a non-empty string",
                            field.name
                        );
                    } else {
                        let graphql_type = self.schema_field_type(&schema, &field.name)?;
                        crate::defra_tools::defra_write::field_literal(graphql_type, literal)
                            .with_context(|| {
                                format!(
                                    "literal filter on `{}` does not match `{graphql_type}`",
                                    field.name
                                )
                            })?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn ensure_well_formed(&self) -> Result<()> {
        if !self.decl.is_well_formed() {
            bail!(
                "query tool `{}` reached execution with an invalid declaration",
                self.decl.tool_name
            );
        }
        anyhow::ensure!(
            !self.decl.filter_fields.iter().any(|field| matches!(
                field.name.trim(),
                "fields" | "limit" | "offset" | "order" | "field_page"
            )),
            "filter field collides with a reserved query argument"
        );
        gents_documents::reject_protected_collection_name(&self.decl.collection)
    }

    async fn collection_schema(&self) -> Result<::schema::CollectionVersion> {
        let version = self
            .access
            .collection_version(&self.decl.collection)
            .await?
            .ok_or_else(|| anyhow!("collection `{}` is not available", self.decl.collection))?;
        Ok(serde_json::from_value(version)?)
    }

    fn schema_field_type<'a>(
        &self,
        schema: &'a ::schema::CollectionVersion,
        name: &str,
    ) -> Result<&'a str> {
        schema
            .fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.kind.graphql_type_name())
            .ok_or_else(|| anyhow!("field `{name}` is absent from `{}`", self.decl.collection))
    }

    async fn filter_parameters(&self) -> Result<Map<String, Value>> {
        let schema = self.collection_schema().await?;
        self.model_filter_fields()
            .map(|field| {
                if field.name == SIGNER_FIELD {
                    let mut shape = json!({"type": "string"});
                    shape["description"] =
                        json!("Keep only documents this DID signed every version of.");
                    return Ok((field.name.clone(), shape));
                }
                let graphql_type = self.schema_field_type(&schema, &field.name)?;
                let parameter_type = format!(
                    "{}{}",
                    graphql_type.trim_end_matches('!'),
                    if field.required { "!" } else { "" }
                );
                let mut shape =
                    gents_store::config_client::schema_introspection::parameters(&parameter_type)?;
                shape["description"] = json!(format!("Filter {} by exact match.", field.name));
                Ok((field.name.clone(), shape))
            })
            .collect()
    }

    fn model_filter_fields(&self) -> impl Iterator<Item = &gents_documents::WriteToolField> {
        self.decl
            .filter_fields
            .iter()
            .filter(|field| field.fill.is_none())
    }

    fn filled_filter_fields(&self) -> impl Iterator<Item = &gents_documents::WriteToolField> {
        self.decl
            .filter_fields
            .iter()
            .filter(|field| field.fill.is_some())
    }

    fn resolve_projection(&self, args: &Map<String, Value>) -> Result<Vec<String>> {
        match args.get("fields") {
            None | Some(Value::Null) => Ok(self.decl.fields.clone()),
            Some(Value::Array(items)) => {
                let mut fields = Vec::new();
                for item in items {
                    let Some(name) = item.as_str().map(str::trim).filter(|name| !name.is_empty())
                    else {
                        bail!(
                            "tool `{}` fields must be a list of field names",
                            self.decl.tool_name
                        );
                    };
                    if !self.decl.fields.iter().any(|allowed| allowed == name) {
                        bail!(
                            "field `{name}` is not in the projection allowlist for tool `{}`",
                            self.decl.tool_name
                        );
                    }
                    if query::is_restricted_field(&self.decl.collection, name) {
                        bail!(
                            "field `{name}` on {:?} is restricted and cannot be queried",
                            self.decl.collection
                        );
                    }
                    if !fields.iter().any(|existing| existing == name) {
                        fields.push(name.to_string());
                    }
                }
                if fields.is_empty() {
                    bail!(
                        "tool `{}` fields must list at least one allowed field",
                        self.decl.tool_name
                    );
                }
                Ok(fields)
            }
            Some(_) => bail!(
                "tool `{}` fields must be a list of field names",
                self.decl.tool_name
            ),
        }
    }

    fn resolve_limit(&self, args: &Map<String, Value>) -> Result<u32> {
        match args.get("limit") {
            None | Some(Value::Null) => Ok(MAX_LIMIT),
            Some(Value::Number(number)) => {
                let Some(limit) = number.as_u64().and_then(|value| u32::try_from(value).ok())
                else {
                    bail!(
                        "tool `{}` limit must be a positive integer",
                        self.decl.tool_name
                    );
                };
                if limit == 0 {
                    bail!(
                        "tool `{}` limit must be a positive integer",
                        self.decl.tool_name
                    );
                }
                Ok(limit.min(MAX_LIMIT))
            }
            Some(_) => bail!(
                "tool `{}` limit must be a positive integer",
                self.decl.tool_name
            ),
        }
    }

    fn resolve_offset(&self, args: &Map<String, Value>) -> Result<u32> {
        match args.get("offset") {
            None | Some(Value::Null) => Ok(0),
            Some(Value::Number(number)) => {
                let Some(offset) = number.as_u64().and_then(|value| u32::try_from(value).ok())
                else {
                    bail!(
                        "tool `{}` offset must be a non-negative integer",
                        self.decl.tool_name
                    );
                };
                ensure!(
                    offset <= MAX_OFFSET,
                    "tool `{}` offset exceeds {MAX_OFFSET}; narrow the filter",
                    self.decl.tool_name
                );
                Ok(offset)
            }
            Some(_) => bail!(
                "tool `{}` offset must be a non-negative integer",
                self.decl.tool_name
            ),
        }
    }

    // An order names only fields the tool may project: ordering by a hidden
    // field would reveal it one comparison at a time.
    fn resolve_order(&self, args: &Map<String, Value>) -> Result<Option<Value>> {
        let Some(order) = args.get("order").filter(|value| !value.is_null()) else {
            return Ok(None);
        };
        let entries: Vec<&Value> = match order {
            Value::Object(_) => vec![order],
            Value::Array(entries) => entries.iter().collect(),
            _ => bail!(
                "tool `{}` order must be an object or array of single-field objects",
                self.decl.tool_name
            ),
        };
        for entry in &entries {
            let Some((field, _)) = entry
                .as_object()
                .filter(|v| v.len() == 1)
                .and_then(|v| v.iter().next())
            else {
                bail!(
                    "tool `{}` order entries name one field each, ASC or DESC",
                    self.decl.tool_name
                );
            };
            ensure!(
                field == "_docID"
                    || (field != SIGNER_FIELD
                        && self.decl.fields.iter().any(|allowed| allowed == field)),
                "tool `{}` cannot order by `{field}`; allowed: {}",
                self.decl.tool_name,
                self.decl.fields.join(", ")
            );
        }
        Ok(Some(order.clone()))
    }

    async fn filter_field_types(
        &self,
        args: &Map<String, Value>,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let mut names = Vec::new();
        for field in &self.decl.filter_fields {
            if field.name == SIGNER_FIELD || field.name == gents_documents::DOC_ID_ARG {
                continue;
            }
            let needs_schema = match &field.fill {
                Some(
                    gents_documents::WriteToolFieldFill::SourceField(_)
                    | gents_documents::WriteToolFieldFill::Literal(_),
                ) => true,
                Some(gents_documents::WriteToolFieldFill::Correlation) => false,
                None => args.get(&field.name).is_some_and(|v| !v.is_null()),
            };
            if needs_schema {
                names.push(field.name.as_str());
            }
        }
        if names.is_empty() {
            return Ok(std::collections::BTreeMap::new());
        }
        let schema = self.collection_schema().await?;
        names
            .into_iter()
            .map(|name| {
                Ok((
                    name.to_owned(),
                    self.schema_field_type(&schema, name)?.to_owned(),
                ))
            })
            .collect()
    }

    fn has_signer_filter_field(&self) -> bool {
        self.decl
            .filter_fields
            .iter()
            .any(|field| field.name == "signer")
    }

    fn resolve_signer(&self, args: &Map<String, Value>) -> Result<Option<bool>> {
        if self.has_signer_filter_field() {
            return Ok(None);
        }
        match args.get("signer") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(flag)) => {
                ensure!(
                    self.decl.fields.iter().any(|allowed| allowed == SIGNER_FIELD),
                    "signer provenance (`{SIGNER_FIELD}`) is not in the projection allowlist for tool `{}`",
                    self.decl.tool_name
                );
                Ok(Some(*flag))
            }
            Some(_) => bail!("tool `{}` signer must be a boolean", self.decl.tool_name),
        }
    }

    fn resolve_filter(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        args: &Map<String, Value>,
        field_types: &std::collections::BTreeMap<String, String>,
    ) -> Result<Option<Value>> {
        for key in args.keys() {
            if matches!(
                key.as_str(),
                "fields" | "limit" | "offset" | "order" | "field_page"
            ) || (key == "signer" && !self.has_signer_filter_field())
            {
                continue;
            }
            if let Some(fill) = self
                .filled_filter_fields()
                .find(|field| field.name == *key)
                .and_then(|field| field.fill.as_ref())
            {
                bail!(
                    "{}",
                    gents_documents::runtime_filled_refusal(
                        "filter",
                        key,
                        &self.decl.tool_name,
                        self.surface_id.as_deref(),
                        fill,
                    )
                );
            }
            if !self.model_filter_fields().any(|field| field.name == *key) {
                bail!(
                    "{}",
                    gents_documents::undeclared_field_refusal(
                        "filter",
                        key,
                        &self.decl.tool_name,
                        self.surface_id.as_deref(),
                        &self
                            .model_filter_fields()
                            .map(|field| field.name.as_str())
                            .collect::<Vec<_>>(),
                    )
                );
            }
        }

        let mut filter = Map::new();
        for field in &self.decl.filter_fields {
            let value = match &field.fill {
                Some(gents_documents::WriteToolFieldFill::Literal(literal)) => {
                    if field.name == SIGNER_FIELD || field.name == gents_documents::DOC_ID_ARG {
                        ensure!(
                            literal.as_str().is_some_and(|s| !s.trim().is_empty()),
                            "invalid filter `{}` for tool `{}`: expected non-empty string literal",
                            field.name,
                            self.decl.tool_name
                        );
                    } else if let Some(schema) = field_types.get(&field.name) {
                        crate::defra_tools::defra_write::field_literal(schema, literal)
                            .with_context(|| {
                                format!(
                                    "invalid filter `{}` for tool `{}`",
                                    field.name, self.decl.tool_name
                                )
                            })?;
                    }
                    Some(literal.clone())
                }
                Some(fill) => {
                    let text = fill.resolve(call, &field.name)?;
                    let typed = match fill {
                        gents_documents::WriteToolFieldFill::Correlation => Value::String(text),
                        gents_documents::WriteToolFieldFill::SourceField(_) => {
                            match field_types.get(&field.name) {
                                Some(schema) => {
                                    crate::defra_tools::defra_write::filled_value(schema, text)
                                        .with_context(|| {
                                            format!(
                                                "invalid filter `{}` for tool `{}`",
                                                field.name, self.decl.tool_name
                                            )
                                        })?
                                }
                                None => Value::String(text),
                            }
                        }
                        gents_documents::WriteToolFieldFill::Literal(_) => {
                            unreachable!("handled in outer match")
                        }
                    };
                    Some(typed)
                }
                None => args.get(&field.name).cloned(),
            };
            match value {
                Some(Value::Null) | None => {
                    if field.required {
                        bail!(
                            "required filter `{}` missing for tool `{}`",
                            field.name,
                            self.decl.tool_name
                        );
                    }
                }
                Some(Value::String(text))
                    if text.trim().is_empty()
                        && !matches!(
                            field.fill,
                            Some(gents_documents::WriteToolFieldFill::Literal(_))
                        ) =>
                {
                    if field.fill.is_some() {
                        bail!(
                            "runtime-filled filter `{}` for tool `{}` must be non-empty",
                            field.name,
                            self.decl.tool_name
                        );
                    }
                    if field.required {
                        bail!(
                            "required filter `{}` missing for tool `{}`",
                            field.name,
                            self.decl.tool_name
                        );
                    }
                }
                Some(value) => {
                    if query::is_restricted_field(&self.decl.collection, &field.name) {
                        bail!(
                            "filter `{}` on {:?} is restricted and cannot be queried",
                            field.name,
                            self.decl.collection
                        );
                    }
                    if field.fill.is_none() {
                        validate_exact_match_filter_value(
                            &self.decl.tool_name,
                            &field.name,
                            field_types.get(&field.name).map(String::as_str),
                            &value,
                        )?;
                    }
                    filter.insert(field.name.clone(), json!({ "_eq": value }));
                }
            }
        }
        if filter.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Value::Object(filter)))
        }
    }
}

impl Tool for BoundedQueryTool {
    const NAME: &'static str = PLACEHOLDER_TOOL_NAME;

    type Error = DefraBoundQueryError;
    type Args = BoundedQueryParams;
    type Output = String;

    fn name(&self) -> String {
        self.decl.tool_name.clone()
    }

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let mut properties = Map::new();
        let fields_items = if self.decl.fields.is_empty() {
            json!({ "type": "string" })
        } else {
            json!({ "type": "string", "enum": self.decl.fields })
        };
        properties.insert(
            "fields".to_string(),
            json!({
                "type": "array",
                "minItems": 1,
                "items": fields_items,
                "description": "Optional subset of allowed fields; omit to return all allowed fields."
            }),
        );
        properties.insert(
            "limit".to_string(),
            json!({
                "type": "integer",
                "description": format!(
                    "Maximum rows to return (default {MAX_LIMIT}, capped at {MAX_LIMIT})."
                )
            }),
        );
        properties.insert(
            "offset".to_string(),
            json!({
                "type": "integer",
                "minimum": 0,
                "description": format!(
                    "Rows to skip before the page (default 0, at most {MAX_OFFSET}). A full page carries next_offset; pass it back for the next page."
                )
            }),
        );
        properties.insert(
            "order".to_string(),
            json!({
                "description": format!(
                    "Sort as an object or array of single-field objects with ASC or DESC, over: {}. _docID breaks ties, so pages do not overlap.",
                    self.decl.fields.join(", ")
                )
            }),
        );
        let mut required = Vec::new();
        match self.filter_parameters().await {
            Ok(filters) => properties.extend(filters),
            Err(error) => {
                tracing::error!(tool = %self.decl.tool_name, %error, "bounded query schema unavailable");
                return ToolDefinition {
                    name: self.decl.tool_name.clone(),
                    description: "Unavailable: collection schema could not be resolved.".into(),
                    parameters: json!({"type":"object", "properties":{}, "additionalProperties":false}),
                };
            }
        }
        for field in self.model_filter_fields() {
            if field.required {
                required.push(Value::String(field.name.clone()));
            }
        }
        let description = if self.decl.description.trim().is_empty() {
            format!(
                "Read documents from the {} collection. The collection is bound; do not name it.",
                self.decl.collection
            )
        } else {
            self.decl.description.clone()
        };
        if self
            .decl
            .fields
            .iter()
            .any(|allowed| allowed == SIGNER_FIELD)
            && !self.has_signer_filter_field()
        {
            properties.insert(
                "signer".to_string(),
                json!({
                    "type": "boolean",
                    "description": "Include verified document signer provenance (`_signer`) on each row (equivalent to including `_signer` in `fields`)."
                }),
            );
        }
        properties.insert("field_page".into(), json!({"type":"object","additionalProperties":false,"required":["doc_id","field"],"properties":{"doc_id":{"type":"string"},"field":{"type":"string"},"offset_bytes":{"type":"integer","minimum":0},"expected_hash":{"type":"string"}},"description":"Recover a complete String field in bounded UTF-8 pages. Field must be selected. Use offset 0 first; continue with next_offset_bytes and value_hash as expected_hash. Existing filters and authorization still apply; changed values require restarting."}));
        ToolDefinition {
            name: self.decl.tool_name.clone(),
            description,
            parameters: json!({
                "type": "object",
                "properties": properties,
                "required": required,
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        self.ensure_well_formed()?;
        let mut fields = self.resolve_projection(&args.0)?;
        let field_types = self.filter_field_types(&args.0).await?;
        let mut filter = self.resolve_filter(call, &args.0, &field_types)?;
        let limit = self.resolve_limit(&args.0)?;
        let offset = self.resolve_offset(&args.0)?;
        let order = self.resolve_order(&args.0)?;
        let signed_by = filter
            .as_mut()
            .and_then(Value::as_object_mut)
            .and_then(|filter| filter.remove(SIGNER_FIELD))
            .map(|only| {
                only["_eq"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow!("filter `{SIGNER_FIELD}` must be a DID string"))
            })
            .transpose()?;
        if filter
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            filter = None;
        }
        let explicit_signer = self.resolve_signer(&args.0)?;
        let field_page = args.0.get("field_page").filter(|v| !v.is_null());
        if explicit_signer == Some(true) && field_page.is_some() {
            return Err(anyhow!(
                "tool `{}` cannot combine `signer: true` with `field_page`",
                self.decl.tool_name
            )
            .into());
        }
        let explicit_fields_include_signer =
            args.0.get("fields").is_some_and(|value| !value.is_null())
                && fields.iter().any(|field| field == SIGNER_FIELD);
        if explicit_signer == Some(false) && explicit_fields_include_signer {
            return Err(anyhow!(
                "tool `{}` cannot combine `signer: false` with `{SIGNER_FIELD}` in `fields`",
                self.decl.tool_name
            )
            .into());
        }
        let project_signer =
            explicit_signer.unwrap_or_else(|| fields.iter().any(|field| field == SIGNER_FIELD));
        fields.retain(|field| field != SIGNER_FIELD);
        if fields.is_empty() {
            fields.push("_docID".into());
        }
        let params = DefraQueryParams {
            collection: self.decl.collection.clone(),
            filter,
            fields,
            limit: Some(limit),
        };
        let scope = CollectionScope::restricted(vec![self.decl.collection.clone()]);
        let mut command: super::QueryParams = params.into();
        if project_signer && field_page.is_none() {
            command.options.insert("signer".into(), json!(true));
        }
        if let Some(page) = field_page {
            command.options.insert("field_page".into(), page.clone());
        } else {
            if offset > 0 {
                command.options.insert("offset".into(), json!(offset));
            }
            if let Some(order) = order {
                command.options.insert("order".into(), order);
            }
        }
        let result = match (&self.access, &self.actor) {
            #[cfg(feature = "embedded-node")]
            (ConfigAccess::Local(local), Some(actor)) => {
                ConfigAccess::transact_local_readonly(
                    local.node(),
                    Some(actor.clone()),
                    "bounded_application_query",
                    |txn| {
                        let command = &command;
                        let scope = &scope;
                        let signed_by = signed_by.as_deref();
                        Box::pin(async move {
                            if let Some(surface_scope) = &self.surface_scope {
                                let surface = self
                                    .surface_id
                                    .as_deref()
                                    .ok_or_else(|| anyhow!("datastore source missing"))?;
                                surface_scope
                                    .revalidate(
                                        txn,
                                        surface,
                                        &gents_documents::SurfaceToolDecl::Query(self.decl.clone()),
                                    )
                                    .await?;
                            }
                            super::command::execute_find_signed_by(txn, command, scope, signed_by)
                                .await
                        })
                    },
                )
                .await?
            }
            (ConfigAccess::Graphql(_), Some(_)) => {
                return Err(anyhow!(
                    "query tool `{}` is actor-scoped, which needs the embedded node; a GraphQL \
                     endpoint reads as its own principal",
                    self.decl.tool_name
                )
                .into());
            }
            // One request, no snapshot: a field page whose value changed
            // since the previous page is caught by its `expected_hash`.
            (_, None)
                if matches!(
                    self.surface_scope.as_ref(),
                    Some(gents_documents::DatastoreSurfaceScope::SelectedAgent(_))
                ) =>
            {
                return Err(anyhow!("datastore surface requires its selected Agent actor").into());
            }
            (_, None) if self.surface_scope.is_some() => {
                let surface_scope = self.surface_scope.as_ref().expect("scope was checked");
                let surface = self
                    .surface_id
                    .as_deref()
                    .ok_or_else(|| anyhow!("datastore source missing"))?;
                self.access
                    .transact_readonly("bounded_application_query", |txn| {
                        let command = &command;
                        let scope = &scope;
                        let signed_by = signed_by.as_deref();
                        Box::pin(async move {
                            surface_scope
                                .revalidate(
                                    txn,
                                    surface,
                                    &gents_documents::SurfaceToolDecl::Query(self.decl.clone()),
                                )
                                .await?;
                            super::command::execute_find_signed_by(txn, command, scope, signed_by)
                                .await
                        })
                    })
                    .await?
            }
            (_, None) => {
                super::command::execute_find_signed_by(
                    &self.access,
                    &command,
                    &scope,
                    signed_by.as_deref(),
                )
                .await?
            }
        };
        let mut payload = result;
        let count = payload["returned_count"].as_u64().unwrap_or(0);
        if payload.get("results").is_some() {
            payload["count"] = json!(count);
        }
        let scanned = payload
            .as_object_mut()
            .and_then(|payload| payload.remove("scanned_count"))
            .and_then(|scanned| scanned.as_u64())
            .unwrap_or(count);
        // A full page may be the last one; the next offset says where the
        // following page starts and the caller stops at the first short one.
        // A signer filter applies after the page is read, so the page it
        // filtered still says where the next one starts.
        if scanned as u32 == limit && field_page.is_none() {
            payload["next_offset"] = json!(offset + scanned as u32);
            payload["limit_note"] = json!(format!(
                "Result set hit the {limit}-row cap; continue with offset {} or narrow the filter.",
                offset + scanned as u32
            ));
        }
        crate::session::output_render::render(
            &payload,
            &[
                "results",
                "field_page",
                "count",
                "next_offset",
                "truncated_fields",
                "field_recovery",
                "limit_note",
            ],
        )
        .map_err(|e| DefraBoundQueryError(anyhow!("failed to serialize query results: {e}")))
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        crate::defra_tools::into_datastore_tool_error(error, |err| &err.0)
    }
}

fn validate_exact_match_filter_value(
    tool_name: &str,
    field_name: &str,
    schema_type: Option<&str>,
    value: &Value,
) -> Result<()> {
    let expected = if field_name == SIGNER_FIELD || field_name == "_docID" {
        Some("String")
    } else {
        schema_type
    };
    let Some(expected) = expected else {
        return Ok(());
    };
    let base = expected.trim_end_matches('!');
    if base == "JSON" {
        return Ok(());
    }
    if let Some(obj) = value.as_object() {
        if let Some(eq_val) = obj.get("_eq").filter(|_| obj.len() == 1) {
            if crate::defra_tools::defra_write::validate_field_input(
                expected,
                false,
                false,
                Some(eq_val),
            )
            .is_ok()
            {
                bail!(
                    "filter `{field_name}` on tool `{tool_name}` takes a direct `{expected}` value for exact match, not a filter operator object (`{value}`); pass `{eq_val}` directly"
                );
            }
            bail!(
                "filter `{field_name}` on tool `{tool_name}` takes a direct `{expected}` value for exact match, not a filter operator object (`{value}`)"
            );
        }
        if obj.keys().any(|k| k.starts_with('_')) {
            bail!(
                "filter `{field_name}` on tool `{tool_name}` takes a direct `{expected}` value for exact match, not a GraphQL filter operator object (`{value}`)"
            );
        }
        bail!(
            "filter `{field_name}` on tool `{tool_name}` expects a direct `{expected}` value for exact match, got object"
        );
    }
    crate::defra_tools::defra_write::validate_field_input(expected, false, false, Some(value))
        .with_context(|| {
            format!(
                "filter `{field_name}` on tool `{tool_name}` expects a direct `{expected}` value for exact match"
            )
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use defra_node::Node as EmbeddedNode;
    use gents_documents::{QueryToolDecl, WriteToolField, WriteToolFieldFill};
    use gents_loop::tool::Tool;

    #[nuclei::test]
    async fn signer_reads_follow_the_document_signer_model() {
        let mut store = crate::test_support::MixedSigningStore::new(
            "type SignedNote { label: String step: Int }",
        )
        .await;
        let reader_did = store.agent_did(0);
        let other_did = store.agent_did(1);
        let histories = [
            ("unsigned", vec!["unsigned"]),
            ("by_reader", vec!["reader"]),
            ("by_other", vec!["other"]),
            ("reader_then_reader", vec!["reader", "reader"]),
            ("reader_then_other", vec!["reader", "other"]),
            ("other_then_reader", vec!["other", "reader"]),
            ("reader_then_unsigned", vec!["reader", "unsigned"]),
        ];
        let mut written = vec![(0, None::<String>); histories.len()];
        let mut signing = false;
        while written
            .iter()
            .zip(&histories)
            .any(|((step, _), (_, writers))| *step < writers.len())
        {
            store.reopen(signing).await;
            for ((step, doc_id), (label, writers)) in written.iter_mut().zip(&histories) {
                while let Some(writer) = writers.get(*step) {
                    let access = match (*writer, signing) {
                        ("reader", true) => store.agent_access(0),
                        ("other", true) => store.agent_access(1),
                        ("unsigned", false) => store.unsigned_access(),
                        _ => break,
                    };
                    let mutation = match &doc_id {
                        None => format!(
                            r#"mutation {{ add_SignedNote(input: {{label: "{label}", step: {step}}}) {{ _docID }} }}"#
                        ),
                        Some(id) => format!(
                            r#"mutation {{ update_SignedNote(filter: {{_docID: {{_eq: "{id}"}}}}, input: {{step: {step}}}) {{ _docID }} }}"#
                        ),
                    };
                    let response = access.write("test.signed_note", &mutation).await.unwrap();
                    doc_id.get_or_insert_with(|| {
                        gents_store::graphql::created_doc_id(&response, "SignedNote")
                            .unwrap()
                            .to_owned()
                    });
                    *step += 1;
                }
            }
            signing = !signing;
        }
        let tool = BoundedQueryTool::new(
            ConfigAccess::local(store.node().clone()),
            QueryToolDecl {
                tool_name: "read_signed_notes".into(),
                collection: "SignedNote".into(),
                description: String::new(),
                fields: vec!["label".into(), SIGNER_FIELD.into()],
                filter_fields: vec![
                    WriteToolField {
                        name: "label".into(),
                        required: true,
                        fill: None,
                    },
                    WriteToolField {
                        name: SIGNER_FIELD.into(),
                        required: false,
                        fill: None,
                    },
                ],
            },
        );
        tool.validate_schema().await.unwrap();
        let read = |args: Map<String, Value>| {
            let tool = &tool;
            async move {
                let output = Tool::call(
                    tool,
                    BoundedQueryParams(args),
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await
                .unwrap();
                serde_json::from_str::<Value>(&output).unwrap()
            }
        };
        for case in gents_lean_vocab::families::document_signer_read::cases::<String, String>() {
            let label = case.input.history.as_str();
            let mut args = Map::from_iter([("label".to_owned(), json!(label))]);
            let unfiltered = read(args.clone()).await;
            assert_eq!(unfiltered["count"], 1, "{unfiltered}");
            let provenance = &unfiltered["results"][0][SIGNER_FIELD];
            let writers = provenance["writers"].as_array().unwrap();
            let wrote = |did: &str| writers.iter().any(|writer| writer == did);
            match case.input.filter.as_str() {
                "none" => {}
                "reader" => {
                    args.insert(SIGNER_FIELD.into(), json!(reader_did));
                }
                "other" => {
                    args.insert(SIGNER_FIELD.into(), json!(other_did));
                }
                filter => panic!("unknown filter {filter}"),
            }
            let filtered = read(args).await;
            case.check(gents_lean_vocab::families::document_signer_read::Read {
                returned: filtered["count"] == 1,
                reader_wrote: wrote(&reader_did),
                other_wrote: wrote(&other_did),
                unsigned: provenance["unsigned"].as_bool().unwrap(),
            });
        }
        drop(tool);
        store.shutdown().await;
    }

    #[test]
    fn a_create_cannot_write_the_signer() {
        let declaration = gents_documents::WriteToolDecl {
            notification: None,
            tool_name: "add_note".into(),
            collection: "SignedNote".into(),
            description: String::new(),
            fields: vec![WriteToolField {
                name: SIGNER_FIELD.into(),
                required: false,
                fill: None,
            }],
            output_obligation: None,
            key_fields: None,
        };
        assert_eq!(
            declaration.validate().unwrap_err().to_string(),
            "field[0] _signer is read from the document's signature and cannot be written"
        );
    }

    #[nuclei::test]
    async fn native_scalar_filters_match_lean_admission() {
        let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
        node.add_collection(
            "type ScalarRecord { text: String count: Int measure: Float64 enabled: Boolean }",
        )
        .await
        .unwrap();
        gents_store::config_client::ConfigAccess::write_local_response(
            &node, "test.scalar_filter.seed",
            r#"mutation { add_ScalarRecord(input: {text: "measurement", count: 86, measure: 0.5, enabled: false}) {_docID} }"#,
        ).await.unwrap();
        for case in
            gents_lean_vocab::families::contracts_write_input_query_filter::cases::<String>()
        {
            let (field, kind) = match case.input.expected.as_str() {
                "text" => ("text", "string"),
                "integer" => ("count", "integer"),
                "number" => ("measure", "number"),
                "boolean" => ("enabled", "boolean"),
                other => panic!("unknown kind {other}"),
            };
            let value = match case.input.actual.as_deref() {
                None => None,
                Some("text") => Some(json!("measurement")),
                Some("integer") => Some(json!(86)),
                Some("number") => Some(json!(0.5)),
                Some("boolean") => Some(json!(false)),
                Some("array") => Some(json!([1])),
                Some("object") => Some(json!({"x":1})),
                Some("null") => Some(Value::Null),
                other => panic!("unknown kind {other:?}"),
            };
            let tool = BoundedQueryTool::new(
                ConfigAccess::local(node.clone()),
                QueryToolDecl {
                    tool_name: "read_scalar".into(),
                    collection: "ScalarRecord".into(),
                    description: String::new(),
                    fields: vec![field.into()],
                    filter_fields: vec![WriteToolField {
                        name: field.into(),
                        required: case.input.required,
                        fill: None,
                    }],
                },
            );
            let definition = tool.definition(String::new()).await;
            assert_eq!(
                definition.parameters["properties"][field]["type"],
                json!(kind)
            );
            let args = value
                .map(|value| Map::from_iter([(field.into(), value)]))
                .unwrap_or_default();
            let result = tool
                .call(
                    BoundedQueryParams(args),
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await;
            if case.input.actual.as_ref() == Some(&case.input.expected) {
                let payload: Value = serde_json::from_str(result.as_ref().unwrap()).unwrap();
                assert_eq!(payload["count"], 1, "{:?}", case.input);
            }
            case.check(result.is_ok());
        }
    }

    async fn node_with_findings() -> Arc<EmbeddedNode> {
        let node = Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        );
        node.add_collection(
            r#"
            type CandidateFinding {
                run_id: String
                finding_id: String
                title: String
            }
        "#,
        )
        .await
        .unwrap();
        node.execute(
            r#"mutation { add_CandidateFinding(input: {
                run_id: "run-42", finding_id: "f1", title: "graphql"
            }) { _docID } }"#,
        )
        .await;
        node.execute(
            r#"mutation { add_CandidateFinding(input: {
                run_id: "other", finding_id: "f2", title: "other-run"
            }) { _docID } }"#,
        )
        .await;
        node
    }

    fn decl() -> QueryToolDecl {
        QueryToolDecl {
            tool_name: "query_candidate_finding".into(),
            collection: "CandidateFinding".into(),
            description: "Load candidate findings for this run.".into(),
            fields: vec!["finding_id".into(), "title".into(), "run_id".into()],
            filter_fields: vec![WriteToolField {
                name: "run_id".into(),
                required: false,
                fill: Some(WriteToolFieldFill::Correlation),
            }],
        }
    }

    #[nuclei::test]
    async fn field_recovery_preserves_complete_contract_and_runtime_scope() {
        let node = node_with_findings().await;
        let text = format!("{}{}", "é".repeat(2001), "😀".repeat(300));
        let mutation = format!(
            "mutation {{ update_CandidateFinding(filter: {{finding_id: {{_eq: \"f1\"}}}}, input: {{title: \"{}\"}}) {{_docID}} }}",
            gents_store::graphql::escape_graphql_string(&text)
        );
        let response = gents_store::config_client::ConfigAccess::write_local_response(
            &node,
            "test.field_recovery.seed",
            &mutation,
        )
        .await
        .unwrap();
        let doc = response.data.as_ref().unwrap()["update_CandidateFinding"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let tool = BoundedQueryTool::new(ConfigAccess::local(node.clone()), decl());
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            correlation: Some("run-42".into()),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        async {
                let initial: Value = serde_json::from_str(&Tool::call(&tool, BoundedQueryParams(json!({"fields":["title"]}).as_object().unwrap().clone()), &scope_call).await.unwrap()).unwrap();
                assert_eq!(initial["truncated"], true);
                assert_eq!(initial["truncated_fields"][0], json!({"row":0,"field":"title","path":"","total_bytes":text.len()}));
                assert_eq!(initial["field_recovery"][0]["total_bytes"], text.len());
                assert_eq!(initial["field_recovery"][0]["doc_id"], doc);
                assert_eq!(initial["field_recovery"][0]["row"], 0);
                assert!(initial["results"][0].get("_docID").is_none());
                assert!(initial["total_bytes"].as_u64().unwrap() > text.len() as u64);
                let mut offset=0; let mut hash=None; let mut recovered=String::new();
                loop {
                    let mut page=json!({"doc_id":doc,"field":"title","offset_bytes":offset});
                    if let Some(hash)=&hash { page["expected_hash"]=json!(hash); }
                    let out: Value=serde_json::from_str(&Tool::call(&tool, BoundedQueryParams(json!({"fields":["title"],"field_page":page}).as_object().unwrap().clone()), &scope_call).await.unwrap()).unwrap();
                    let page=&out["field_page"];
                    recovered.push_str(page["text"].as_str().unwrap());
                    hash=Some(page["value_hash"].as_str().unwrap().to_owned());
                    offset=page["next_offset_bytes"].as_u64().unwrap();
                    if page["complete"] == true { break; }
                }
                assert_eq!(recovered,text);
                for page in [json!({"doc_id":doc,"field":"run_id"}),json!({"doc_id":doc,"field":"title","offset_bytes":1}),json!({"doc_id":doc,"field":"title","offset_bytes":2}),json!({"doc_id":doc,"field":"title","expected_hash":"changed"})] {
                    assert!(Tool::call(&tool, BoundedQueryParams(json!({"fields":["title"],"field_page":page}).as_object().unwrap().clone()), &scope_call).await.is_err());
                }
                let other = gents_store::config_client::ConfigAccess::local(node.clone()).execute("{ CandidateFinding(filter: {finding_id: {_eq: \"f2\"}}) {_docID} }").await.unwrap();
                let other_doc=&other["data"]["CandidateFinding"][0]["_docID"];
                assert!(Tool::call(&tool, BoundedQueryParams(json!({"fields":["title"],"field_page":{"doc_id":other_doc,"field":"title"}}).as_object().unwrap().clone()), &scope_call).await.is_err());
                gents_store::config_client::ConfigAccess::write_local(&node,"test.field_recovery.change",&format!("mutation {{update_CandidateFinding(docID: \"{}\", input: {{title: \"changed\"}}) {{_docID}}}}",gents_store::graphql::escape_graphql_string(&doc))).await.unwrap();
                assert!(Tool::call(&tool, BoundedQueryParams(json!({"fields":["title"],"field_page":{"doc_id":doc,"field":"title","offset_bytes":2,"expected_hash":hash.unwrap()}}).as_object().unwrap().clone()), &scope_call).await.is_err());
            }.await;
    }

    #[nuclei::test]
    async fn actor_scoped_query_completes_while_mutation_gate_is_held() {
        let node = node_with_findings().await;
        let holder = gents_store::config_client::ConfigApplyTxn::begin_local(&node, None)
            .await
            .unwrap();
        let mut declaration = decl();
        declaration.filter_fields.clear();
        let tool = BoundedQueryTool::new(ConfigAccess::local(Arc::clone(&node)), declaration)
            .with_actor(
                ::identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")
                    .unwrap(),
            );
        let result = nuclei::time::timeout(
            std::time::Duration::from_secs(10),
            Tool::call(
                &tool,
                BoundedQueryParams(Map::new()),
                &gents_loop::tool::ToolCallEnvelope::default(),
            ),
        )
        .await
        .expect("actor read must not wait for mutation gate")
        .unwrap();
        assert!(result.contains("f1"));
        assert!(result.contains("f2"));
        assert!(result.contains("\"count\": 2"));
        holder.commit().await.unwrap();
    }

    #[nuclei::test]
    async fn queries_only_the_correlated_run() {
        let node = node_with_findings().await;
        let tool = BoundedQueryTool::new(ConfigAccess::local(Arc::clone(&node)), decl());
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            correlation: Some("run-42".to_string()),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        let out = async {
            Tool::call(&tool, BoundedQueryParams(Map::new()), &scope_call)
                .await
                .expect("query")
        }
        .await;
        assert!(out.contains("f1"));
        assert!(!out.contains("other-run"));
        assert!(out.contains("\"count\": 1"));
    }

    #[nuclei::test]
    async fn hides_filled_filter_and_rejects_model_override() {
        let node = node_with_findings().await;
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), decl());
        let definition = Tool::definition(&tool, String::new()).await;
        let properties = definition.parameters["properties"].as_object().unwrap();
        assert!(properties.contains_key("fields"));
        assert!(!properties.contains_key("run_id"));
        assert!(!properties.contains_key("collection"));

        let mut args = Map::new();
        args.insert("run_id".into(), json!("model-value"));
        let err = Tool::call(
            &tool,
            BoundedQueryParams(args),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("runtime-filled"));
    }

    #[nuclei::test]
    async fn rejects_fields_outside_the_allowlist() {
        let node = node_with_findings().await;
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), decl());
        let mut args = Map::new();
        args.insert("fields".into(), json!(["_docID"]));
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            correlation: Some("run-42".to_string()),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        async {
            let err = Tool::call(&tool, BoundedQueryParams(args), &scope_call)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("allowlist"));
        }
        .await;
    }

    #[nuclei::test]
    async fn rejects_a_persisted_protected_collection_at_execution() {
        let node = node_with_findings().await;
        let mut protected = decl();
        protected.collection = gents_protocol::schemas::EVAL_VERDICT_NAME.into();
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), protected);
        assert!(!tool.is_well_formed());
        let err = Tool::call(
            &tool,
            BoundedQueryParams(Map::new()),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("protected"), "{err:#}");
    }

    #[nuclei::test]
    async fn projection_fields_do_not_grant_filter_arguments() {
        let node = node_with_findings().await;
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), decl())
            .declared_by(Some("findings".into()));
        let args = serde_json::from_value(json!({"title":"graphql"})).unwrap();
        let error = Tool::call(
            &tool,
            BoundedQueryParams(args),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        for detail in [
            "filter `title` is not permitted",
            "filter_fields declares filter arguments",
            r#"surface "findings", entry "query_candidate_finding""#,
            "next request",
        ] {
            assert!(error.contains(detail), "{error}");
        }
    }

    async fn node_with_many_findings(rows: usize) -> Arc<EmbeddedNode> {
        let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
        node.add_collection(
            "type CandidateFinding { run_id: String finding_id: String title: String }",
        )
        .await
        .unwrap();
        for index in 0..rows {
            node.execute(&format!(
                r#"mutation {{ add_CandidateFinding(input: {{ run_id: "run-42", finding_id: "f{index:03}", title: "t{index:03}" }}) {{ _docID }} }}"#
            ))
            .await;
        }
        node
    }

    fn titles(payload: &Value) -> Vec<String> {
        payload["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["finding_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// the finding tool without a runtime-filled filter: pages need no request context
    fn plain_decl() -> QueryToolDecl {
        QueryToolDecl {
            filter_fields: Vec::new(),
            ..decl()
        }
    }

    async fn call_unscoped(tool: &BoundedQueryTool, args: Value) -> Result<Value> {
        let text = Tool::call(
            tool,
            BoundedQueryParams(args.as_object().unwrap().clone()),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| anyhow!("{error}"))?;
        Ok(serde_json::from_str(&text)?)
    }

    #[nuclei::test]
    async fn pages_through_the_cap_with_offset_and_a_stable_order() {
        let node = node_with_many_findings(7).await;
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), plain_decl());
        let first = call_unscoped(
            &tool,
            json!({"fields":["finding_id"],"limit":3,"order":{"finding_id":"ASC"}}),
        )
        .await
        .unwrap();
        assert_eq!(titles(&first), ["f000", "f001", "f002"]);
        assert_eq!(first["count"], 3);
        assert_eq!(first["next_offset"], 3);
        assert!(first["limit_note"].as_str().unwrap().contains("offset 3"));
        let second = call_unscoped(
            &tool,
            json!({"fields":["finding_id"],"limit":3,"offset":3,"order":{"finding_id":"ASC"}}),
        )
        .await
        .unwrap();
        assert_eq!(titles(&second), ["f003", "f004", "f005"]);
        assert_eq!(second["next_offset"], 6);
        let last = call_unscoped(
            &tool,
            json!({"fields":["finding_id"],"limit":3,"offset":6,"order":{"finding_id":"ASC"}}),
        )
        .await
        .unwrap();
        assert_eq!(titles(&last), ["f006"]);
        assert_eq!(last["count"], 1);
        assert!(last.get("next_offset").is_none(), "{last}");
        assert!(last.get("limit_note").is_none(), "{last}");
        let descending = call_unscoped(
            &tool,
            json!({"fields":["finding_id"],"limit":2,"order":[{"finding_id":"DESC"}]}),
        )
        .await
        .unwrap();
        assert_eq!(titles(&descending), ["f006", "f005"]);
        let past_the_end = call_unscoped(
            &tool,
            json!({"fields":["finding_id"],"limit":3,"offset":40}),
        )
        .await
        .unwrap();
        assert_eq!(past_the_end["count"], 0);
        assert!(past_the_end.get("next_offset").is_none());
    }

    #[nuclei::test]
    async fn literal_filter_is_hidden_unoverrideable_and_enforced_without_runtime_context() {
        let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
        node.add_collection(
            "type Article { title: String status: String version: Int published: Boolean }",
        )
        .await
        .unwrap();
        let access = ConfigAccess::local(Arc::clone(&node));
        access
            .write(
                "test.literal_query.seed",
                r#"mutation { create_Article(input: [
                    { title: "draft-one", status: "draft", version: 1, published: false },
                    { title: "pub-v1", status: "published", version: 1, published: true },
                    { title: "pub-v2", status: "published", version: 2, published: true }
                ]) { _docID } }"#,
            )
            .await
            .unwrap();

        let decl = QueryToolDecl {
            tool_name: "list_published_v2".into(),
            collection: "Article".into(),
            description: "Read only published v2 articles".into(),
            fields: vec![
                "title".into(),
                "status".into(),
                "version".into(),
                "published".into(),
            ],
            filter_fields: vec![
                WriteToolField {
                    name: "status".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!("published"))),
                },
                WriteToolField {
                    name: "version".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!(2))),
                },
                WriteToolField {
                    name: "published".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!(true))),
                },
                WriteToolField {
                    name: "title".into(),
                    required: false,
                    fill: None,
                },
            ],
        };
        let tool = BoundedQueryTool::new(access.clone(), decl);
        tool.validate_schema().await.unwrap();

        let def = Tool::definition(&tool, String::new()).await;
        let props = def.parameters["properties"].as_object().unwrap();
        assert!(props.contains_key("title"));
        assert!(!props.contains_key("status"));
        assert!(!props.contains_key("version"));
        assert!(!props.contains_key("published"));

        let override_err = call_unscoped(&tool, json!({"status": "draft"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            override_err.contains("is fixed by the surface"),
            "{override_err}"
        );

        // Unscoped call (no AgentRequest/trigger context) enforces every literal filter.
        let result = call_unscoped(&tool, json!({})).await.unwrap();
        assert_eq!(result["count"], 1);
        assert_eq!(result["results"][0]["title"], "pub-v2");

        // Type-mismatched literal filter fails validate_schema and call cleanly.
        let bad_tool = BoundedQueryTool::new(
            access,
            QueryToolDecl {
                tool_name: "bad_literal".into(),
                collection: "Article".into(),
                description: String::new(),
                fields: vec!["title".into()],
                filter_fields: vec![WriteToolField {
                    name: "version".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!("not-an-int"))),
                }],
            },
        );
        assert!(bad_tool.validate_schema().await.is_err());
        assert!(call_unscoped(&bad_tool, json!({})).await.is_err());
    }

    #[nuclei::test]
    async fn refuses_an_order_outside_the_allowlist_and_a_bad_offset() {
        let node = node_with_many_findings(1).await;
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), plain_decl());
        let hidden = call_unscoped(&tool, json!({"order":{"_version":"ASC"}}))
            .await
            .unwrap_err()
            .to_string();
        assert!(hidden.contains("cannot order by `_version`"), "{hidden}");
        let shape = call_unscoped(&tool, json!({"order":"finding_id"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            shape.contains("order must be an object or array"),
            "{shape}"
        );
        let negative = call_unscoped(&tool, json!({"offset":-1}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            negative.contains("offset must be a non-negative integer"),
            "{negative}"
        );
        let deep = call_unscoped(&tool, json!({"offset": MAX_OFFSET + 1}))
            .await
            .unwrap_err()
            .to_string();
        assert!(deep.contains("offset exceeds 100000"), "{deep}");
        let by_doc_id = call_unscoped(
            &tool,
            json!({"fields":["finding_id"],"order":{"_docID":"ASC"}}),
        )
        .await
        .unwrap();
        assert_eq!(by_doc_id["count"], 1);
    }

    #[nuclei::test]
    async fn rejects_zero_limit() {
        let node = node_with_findings().await;
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), decl());
        let mut args = Map::new();
        args.insert("limit".into(), json!(0));
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            correlation: Some("run-42".to_string()),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        let err = async {
            Tool::call(&tool, BoundedQueryParams(args), &scope_call)
                .await
                .unwrap_err()
        }
        .await;
        assert!(err.to_string().contains("positive integer"));
    }

    #[nuclei::test]
    async fn exact_match_filter_validates_scalar_types_schema_pins_fields_and_null_field_page_is_ignored(
    ) {
        let node = node_with_findings().await;
        let mut d = plain_decl();
        d.filter_fields = vec![WriteToolField {
            name: "finding_id".into(),
            required: false,
            fill: None,
        }];
        let tool = BoundedQueryTool::new(ConfigAccess::local(node), d.clone());

        let def = tool.definition(String::new()).await;
        let fields_schema = &def.parameters["properties"]["fields"];
        assert_eq!(fields_schema["minItems"], json!(1), "{fields_schema}");
        assert_eq!(
            fields_schema["items"]["enum"],
            json!(d.fields),
            "{fields_schema}"
        );

        let op_err = call_unscoped(&tool, json!({"finding_id": {"_eq": "f-1"}}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            op_err.contains("direct `String` value for exact match")
                && op_err.contains("not a filter operator object")
                && op_err.contains(r#"pass `"f-1"` directly"#),
            "{op_err}"
        );

        let bad_eq_err = call_unscoped(&tool, json!({"finding_id": {"_eq": 123}}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            bad_eq_err.contains("direct `String` value for exact match")
                && bad_eq_err.contains("not a filter operator object")
                && !bad_eq_err.contains("pass `123` directly"),
            "{bad_eq_err}"
        );

        let type_err = call_unscoped(&tool, json!({"finding_id": 123}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            type_err.contains("direct `String` value for exact match"),
            "{type_err}"
        );

        let ok = call_unscoped(
            &tool,
            json!({"fields": ["finding_id"], "field_page": null, "limit": 1}),
        )
        .await
        .expect("null field_page should be ignored");
        assert_eq!(ok["count"], 1, "{ok}");
    }

    #[nuclei::test]
    async fn accepts_signer_boolean_option_matching_allowlist() {
        let node = node_with_findings().await;
        let mut with_signer_decl = plain_decl();
        with_signer_decl.fields.push(SIGNER_FIELD.into());
        let with_signer =
            BoundedQueryTool::new(ConfigAccess::local(node.clone()), with_signer_decl);
        let def = with_signer.definition(String::new()).await;
        assert_eq!(
            def.parameters["properties"]["signer"]["type"],
            json!("boolean"),
            "{def:?}"
        );

        let explicit_true = call_unscoped(
            &with_signer,
            json!({"fields": ["finding_id"], "signer": true, "limit": 1}),
        )
        .await
        .expect("signer: true should project _signer even when omitted from fields");
        assert!(
            explicit_true["results"][0].get(SIGNER_FIELD).is_some(),
            "{explicit_true}"
        );

        let explicit_false = call_unscoped(&with_signer, json!({"signer": false, "limit": 1}))
            .await
            .expect("signer: false should omit _signer");
        assert!(
            explicit_false["results"][0].get(SIGNER_FIELD).is_none(),
            "{explicit_false}"
        );

        let conflict_err = call_unscoped(
            &with_signer,
            json!({"fields": ["finding_id", SIGNER_FIELD], "signer": false}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            conflict_err.contains("cannot combine `signer: false`"),
            "{conflict_err}"
        );

        let page_err = call_unscoped(
            &with_signer,
            json!({"fields": ["title"], "signer": true, "field_page": {"doc_id": "bae-1", "field": "title"}}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            page_err.contains("cannot combine `signer: true` with `field_page`"),
            "{page_err}"
        );

        let without_signer = BoundedQueryTool::new(ConfigAccess::local(node), plain_decl());
        let no_signer_def = without_signer.definition(String::new()).await;
        assert!(
            no_signer_def.parameters["properties"]
                .get("signer")
                .is_none(),
            "{no_signer_def:?}"
        );
        for flag in [true, false] {
            let err = call_unscoped(&without_signer, json!({"signer": flag}))
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("not in the projection allowlist"),
                "signer={flag}: {err}"
            );
        }
    }
}
