use anyhow::Result;
use gents_protocol::tool_names::{
    AGENT_TOOL_NAMES, CONTEXT_BUDGET_TOOL_NAME, DB_TOOL_NAME, EXTERNAL_IMPORT_TOOL_NAME,
    MEMORY_TOOL_NAME, META_TOOL_NAMES, PROCESS_TOOL_NAMES, SESSION_HISTORY_TOOL_NAME,
};

/// `name` is trimmed at deserialization; the field name is interpolated verbatim
/// as a GraphQL input key, so stray whitespace would otherwise corrupt the
/// mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(rename_all = "snake_case"))]
#[cfg_attr(feature = "schema-gen", schemars(rename_all = "snake_case"))]
pub enum WriteToolFieldFill {
    Correlation,
    SourceField(String),
    #[cfg_attr(feature = "typescript", ts(type = "string | number | boolean"))]
    #[cfg_attr(
        feature = "schema-gen",
        schemars(schema_with = "scalar_literal_schema")
    )]
    Literal(serde_json::Value),
}

#[cfg(feature = "schema-gen")]
fn scalar_literal_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["string", "number", "boolean"]
    })
}

pub(crate) fn is_scalar_literal(value: &serde_json::Value) -> bool {
    matches!(
        value,
        serde_json::Value::String(_) | serde_json::Value::Number(_) | serde_json::Value::Bool(_)
    )
}

impl serde::Serialize for WriteToolFieldFill {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Correlation => serializer.serialize_str("correlation"),
            Self::SourceField(field) => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("source_field", field)?;
                map.end()
            }
            Self::Literal(value) => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("literal", value)?;
                map.end()
            }
        }
    }
}

impl<'de> serde::Deserialize<'de> for WriteToolFieldFill {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(value) if value == "correlation" => Ok(Self::Correlation),
            serde_json::Value::Object(map) if map.len() == 1 => {
                if let Some(source) = map.get("source_field") {
                    let field = source.as_str().ok_or_else(|| {
                        serde::de::Error::custom(
                            "fill object must contain exactly one string source_field",
                        )
                    })?;
                    gents_store::graphql::validate_graphql_name(field)
                        .map_err(serde::de::Error::custom)?;
                    Ok(Self::SourceField(field.to_string()))
                } else if let Some(literal) = map.get("literal") {
                    if !is_scalar_literal(literal) {
                        return Err(serde::de::Error::custom(
                            "fill literal must be a scalar string, number, or boolean (null, array, and object are not allowed)",
                        ));
                    }
                    Ok(Self::Literal(literal.clone()))
                } else {
                    Err(serde::de::Error::custom(
                        "fill object must contain exactly one \"source_field\" or \"literal\" key",
                    ))
                }
            }
            _ => Err(serde::de::Error::custom(
                "fill must be \"correlation\", {\"source_field\":\"field\"}, or {\"literal\":<scalar>}",
            )),
        }
    }
}

impl WriteToolFieldFill {
    /// True for fills that read from the running request or trigger context
    /// (`correlation` and `source_field`), false for a constant `literal`.
    pub fn is_runtime_fill(&self) -> bool {
        matches!(self, Self::Correlation | Self::SourceField(_))
    }

    /// Resolve this fill from the current tool-call runtime context. Shared by
    /// the bounded write and query tools so the correlation / source-field
    /// vocabulary cannot drift.
    pub fn resolve(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        field_name: &str,
    ) -> Result<String> {
        self.resolve_optional(call, field_name)?.ok_or_else(|| {
            let source = match self {
                Self::Correlation => "correlation",
                Self::SourceField(source_field) => source_field,
                Self::Literal(_) => "literal",
            };
            anyhow::anyhow!(
                "runtime-filled field `{field_name}` requires source field `{source}` in trigger context"
            )
        })
    }

    /// Like [`Self::resolve`], but also rejects empty or whitespace-only
    /// captured values so required runtime-filled write fields fail closed.
    pub fn resolve_non_empty(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        field_name: &str,
    ) -> Result<String> {
        let value = self.resolve(call, field_name)?;
        if let Self::SourceField(source_field) = self {
            if value.trim().is_empty() {
                anyhow::bail!(
                    "runtime-filled field `{field_name}` requires non-empty source field `{source_field}` in trigger context"
                );
            }
        }
        Ok(value)
    }

    /// Like [`Self::resolve`], but a source field the trigger did not capture
    /// (absent or null on the source document) resolves to `None`. Bounded
    /// writes use this to omit an unset optional fill; query filters and
    /// plugin inputs keep [`Self::resolve`] so a missing scope fails closed.
    pub fn resolve_optional(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        field_name: &str,
    ) -> Result<Option<String>> {
        if let Self::Literal(value) = self {
            return match value {
                serde_json::Value::String(text) => Ok(Some(text.clone())),
                other => {
                    anyhow::bail!("literal fill {other} on field `{field_name}` is not a string")
                }
            };
        }
        let runtime = call.runtime().ok_or_else(|| {
            anyhow::anyhow!(
                "runtime-filled field `{field_name}` requires an active AgentRequest context"
            )
        })?;
        match self {
            Self::Correlation => runtime
                .correlation
                .filter(|value| !value.trim().is_empty())
                .map(Some)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "runtime-filled field `{field_name}` requires a non-empty correlation"
                    )
                }),
            Self::SourceField(source_field) => Ok(runtime.source_fields.get(source_field).cloned()),
            Self::Literal(_) => unreachable!("handled above"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct WriteToolField {
    pub name: String,
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional))]
    #[cfg_attr(feature = "schema-gen", schemars(default))]
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub fill: Option<WriteToolFieldFill>,
}

impl<'de> serde::Deserialize<'de> for WriteToolField {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Raw {
            name: String,
            #[serde(default)]
            required: bool,
            #[serde(default)]
            fill: Option<WriteToolFieldFill>,
        }
        let raw = Raw::deserialize(deserializer).map_err(|error| {
            serde::de::Error::custom(format!(
                "{error}; create fields and query filter_fields use objects: {{\"name\":\"correlation\"}}. Query fields use strings: \"correlation\""
            ))
        })?;
        Ok(WriteToolField {
            name: raw.name.trim().to_string(),
            required: raw.required,
            fill: raw.fill,
        })
    }
}

/// A declarative, schema-bounded document-write tool. Each declaration becomes
/// one runtime `BoundedWriteTool` that writes exactly one validated document to
/// one collection. DatastoreToolSurface.entries owns these canonical declarations;
/// Tools.datastore selects the surfaces by their owner-scoped document IDs.
/// `tool_name` and `collection` are trimmed at deserialization; `description`
/// is preserved verbatim.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct WriteToolDecl {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub notification: Option<crate::mailbox_write_decl::MailboxNotificationPolicy>,
    pub tool_name: String,
    pub collection: String,
    #[cfg_attr(feature = "typescript", ts(as = "Option<String>", optional))]
    #[cfg_attr(feature = "schema-gen", schemars(default))]
    pub description: String,
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<WriteToolField>>", optional)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(default))]
    pub fields: Vec<WriteToolField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub output_obligation: Option<WriteToolOutputObligation>,
    /// Upsert keys: a write updates the document whose key fields equal the
    /// input's, or creates one when none does.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub key_fields: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum WriteToolOutputObligationScope {
    Request,
    Trigger,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct WriteToolOutputObligation {
    pub scope: WriteToolOutputObligationScope,
    #[serde(default = "default_minimum_writes")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<usize>", optional))]
    pub minimum_writes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub expected_count_field: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputObligationDecision {
    Continue,
    Complete,
    Reject,
}

impl<'de> serde::Deserialize<'de> for WriteToolOutputObligation {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Raw {
            scope: WriteToolOutputObligationScope,
            #[serde(default = "default_minimum_writes")]
            minimum_writes: usize,
            #[serde(default)]
            expected_count_field: Option<String>,
        }

        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            scope: raw.scope,
            minimum_writes: raw.minimum_writes,
            expected_count_field: raw
                .expected_count_field
                .map(|field| field.trim().to_string())
                .filter(|field| !field.is_empty()),
        })
    }
}

impl WriteToolOutputObligation {
    pub fn applies_to(&self, has_automated_trigger_lineage: bool) -> bool {
        match self.scope {
            WriteToolOutputObligationScope::Request => true,
            WriteToolOutputObligationScope::Trigger => has_automated_trigger_lineage,
        }
    }

    pub fn decision(
        &self,
        completed_writes: usize,
        expected_writes: Option<usize>,
        count_valid: bool,
    ) -> OutputObligationDecision {
        if !count_valid {
            return OutputObligationDecision::Reject;
        }
        if let Some(expected_writes) = expected_writes {
            if expected_writes < self.minimum_writes || completed_writes > expected_writes {
                return OutputObligationDecision::Reject;
            }
            if completed_writes == expected_writes {
                return OutputObligationDecision::Complete;
            }
            return OutputObligationDecision::Continue;
        }
        if completed_writes >= self.minimum_writes {
            OutputObligationDecision::Complete
        } else {
            OutputObligationDecision::Continue
        }
    }
}

const fn default_minimum_writes() -> usize {
    1
}

impl<'de> serde::Deserialize<'de> for WriteToolDecl {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Raw {
            tool_name: String,
            #[serde(default)]
            notification: Option<crate::mailbox_write_decl::MailboxNotificationPolicy>,
            collection: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            fields: Vec<WriteToolField>,
            #[serde(default)]
            output_obligation: Option<WriteToolOutputObligation>,
            #[serde(default)]
            key_fields: Option<Vec<String>>,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(WriteToolDecl {
            notification: raw.notification,
            tool_name: raw.tool_name.trim().to_string(),
            collection: raw.collection.trim().to_string(),
            description: raw.description,
            fields: raw.fields,
            output_obligation: raw.output_obligation,
            key_fields: raw
                .key_fields
                .map(|keys| keys.iter().map(|key| key.trim().to_string()).collect()),
        })
    }
}

pub(crate) fn validate_write_collection(tool_name: &str, collection: &str) -> Result<()> {
    if tool_name.trim().is_empty() {
        anyhow::bail!("tool_name must be non-empty");
    }
    gents_store::graphql::validate_collection_identifier(collection)
        .map_err(|error| anyhow::anyhow!("invalid collection {collection:?}: {error}"))?;
    reject_protected_collection_name(collection)?;
    reject_managed_collection_name(collection)?;
    reject_workspace_datastore_write(collection)?;
    Ok(())
}

pub(crate) fn validate_write_fields(
    fields: &[WriteToolField],
    reject_doc_id: bool,
    reject_duplicates: bool,
) -> Result<()> {
    let mut seen = rapidhash::RapidHashSet::default();
    for (index, field) in fields.iter().enumerate() {
        let name = field.name.trim();
        if name.is_empty() {
            anyhow::bail!("invalid field[{index}] name: empty name");
        }
        gents_store::graphql::validate_graphql_name(name).map_err(|error| {
            anyhow::anyhow!("invalid field[{index}] name {:?}: {error}", field.name)
        })?;
        if name == crate::SIGNER_FIELD {
            anyhow::bail!(
                "field[{index}] {} is read from the document's signature and cannot be written",
                crate::SIGNER_FIELD
            );
        }
        if reject_doc_id && name == crate::DOC_ID_ARG {
            anyhow::bail!(
                "field[{index}] {} is the document identity and cannot be declared as a writable field",
                crate::DOC_ID_ARG
            );
        }
        if reject_duplicates && !seen.insert(name) {
            anyhow::bail!(
                "duplicate field name {:?}; each field in a declaration must have a unique name",
                name
            );
        }
        if field.required {
            match &field.fill {
                Some(WriteToolFieldFill::Correlation) => {
                    anyhow::bail!(
                        "field[{index}] {:?} is runtime-filled and cannot be required",
                        field.name
                    );
                }
                Some(WriteToolFieldFill::Literal(_)) => {
                    anyhow::bail!(
                        "field[{index}] {:?} is fixed by the surface and cannot be required",
                        field.name
                    );
                }
                _ => {}
            }
        }
        if let Some(WriteToolFieldFill::SourceField(source_field)) = &field.fill {
            gents_store::graphql::validate_graphql_name(source_field).map_err(|error| {
                anyhow::anyhow!("field[{index}] has invalid source_field {source_field:?}: {error}")
            })?;
        }
        if let Some(WriteToolFieldFill::Literal(value)) = &field.fill {
            anyhow::ensure!(
                is_scalar_literal(value),
                "field[{index}] {:?} literal fill must be a scalar string, number, or boolean",
                field.name
            );
        }
        if name == "requester_did"
            && !field
                .fill
                .as_ref()
                .is_some_and(WriteToolFieldFill::is_runtime_fill)
        {
            anyhow::bail!(
                "field[{index}] requester_did is node identity and must be runtime-filled"
            );
        }
    }
    Ok(())
}

impl WriteToolDecl {
    /// Validate the declaration once for every registration and execution path.
    pub fn validate(&self) -> Result<()> {
        validate_write_collection(&self.tool_name, &self.collection)?;
        validate_write_fields(&self.fields, false, false)?;
        if let Some(keys) = &self.key_fields {
            anyhow::ensure!(!keys.is_empty(), "key_fields must name at least one field");
            let mut seen_keys = rapidhash::RapidHashSet::default();
            for (index, key) in keys.iter().enumerate() {
                let trimmed = key.trim();
                anyhow::ensure!(
                    self.fields.iter().any(|field| field.name == trimmed),
                    "key_fields[{index}] {key:?} is not one of the declared fields"
                );
                anyhow::ensure!(
                    seen_keys.insert(trimmed),
                    "key_fields[{index}] {key:?} is named twice"
                );
            }
        }
        Ok(())
    }

    /// Boolean form used by tool advertisement and registration filters.
    pub fn is_well_formed(&self) -> bool {
        self.validate().is_ok()
    }

    pub fn output_obligation_is_well_formed(&self) -> bool {
        self.output_obligation.as_ref().is_none_or(|obligation| {
            obligation.minimum_writes > 0
                && obligation.expected_count_field.as_ref().is_none_or(|name| {
                    self.fields
                        .iter()
                        .any(|field| field.name == *name && field.required && field.fill.is_none())
                })
        })
    }
}

pub(crate) fn validate_write_tool_declarations(
    decls: &[WriteToolDecl],
    cli_tool_names: &[String],
    additional_tool_names: &[String],
) -> Result<()> {
    let cli_tool_names = cli_tool_names
        .iter()
        .map(|name| name.trim())
        .collect::<rapidhash::RapidHashSet<_>>();
    let additional_tool_names = additional_tool_names
        .iter()
        .map(|name| name.trim())
        .collect::<rapidhash::RapidHashSet<_>>();
    let mut seen_tool_names = rapidhash::RapidHashSet::default();
    for (i, decl) in decls.iter().enumerate() {
        decl.validate().map_err(|error| {
            anyhow::anyhow!(
                "write_tools[{i}] (tool {:?}) is malformed: {error}",
                decl.tool_name
            )
        })?;
        crate::mailbox_write_decl::validate_mailbox_write_decl(decl).map_err(|error| {
            anyhow::anyhow!(
                "write_tools[{i}] (tool {:?}) violates mailbox registration policy: {error}",
                decl.tool_name
            )
        })?;
        if !decl.output_obligation_is_well_formed() {
            return Err(anyhow::anyhow!(
                "write_tools[{i}] (tool {:?}) output_obligation.minimum_writes must be greater than zero and output_obligation.expected_count_field, when present, must name a required model-provided field",
                decl.tool_name
            ));
        }
        reject_tool_name_surface_collisions(
            "write_tools",
            i,
            &decl.tool_name,
            "write tools",
            &cli_tool_names,
            &additional_tool_names,
        )?;
        let mut seen_field_names = rapidhash::RapidHashSet::default();
        for (j, field) in decl.fields.iter().enumerate() {
            if !seen_field_names.insert(field.name.trim()) {
                return Err(anyhow::anyhow!(
                    "write_tools[{i}] (tool {:?}) has a duplicate field name {:?}; each WriteToolField in a declaration must have a unique name",
                    decl.tool_name,
                    field.name.trim()
                ));
            }
            if let Some(WriteToolFieldFill::SourceField(source_field)) = &field.fill {
                gents_store::graphql::validate_graphql_name(source_field).map_err(|error| {
                    anyhow::anyhow!(
                        "write_tools[{i}] (tool {:?}) field[{j}] has invalid source_field {:?}: {error}",
                        decl.tool_name,
                        source_field,
                    )
                })?;
            }
        }
        if !seen_tool_names.insert(decl.tool_name.trim()) {
            return Err(anyhow::anyhow!(
                "write_tools has a duplicate tool_name {:?}; each declared write tool must have a unique tool_name",
                decl.tool_name.trim()
            ));
        }
    }
    Ok(())
}

/// True when `name` is already claimed by the built-in tool surface: the native
/// file/shell tools, the meta tools, the agent/process control tools, or the
/// built-in singletons (including the durable goal tools).
///
/// A colliding `write_tools` declaration would register two tools under one
/// advertised name with last-write-wins — silently shadowing the built-in — so
/// the apply/ingest validators reject the collision instead.
pub fn is_reserved_builtin_tool_name(name: &str) -> bool {
    let name = name.trim();

    const SINGLETON_TOOL_NAMES: &[&str] = &[
        DB_TOOL_NAME,
        CONTEXT_BUDGET_TOOL_NAME,
        SESSION_HISTORY_TOOL_NAME,
        MEMORY_TOOL_NAME,
        gents_protocol::tool_names::ASK_TOOL_NAME,
        EXTERNAL_IMPORT_TOOL_NAME,
        gents_protocol::goal_names::GOAL_TOOL_NAME,
    ];

    gents_protocol::tool_names::NATIVE_TOOL_NAMES.contains(&name)
        || name == gents_protocol::tool_names::LSP_TOOL_NAME
        || META_TOOL_NAMES.contains(&name)
        || AGENT_TOOL_NAMES.contains(&name)
        || PROCESS_TOOL_NAMES.contains(&name)
        || SINGLETON_TOOL_NAMES.contains(&name)
        || gents_protocol::tool_names::SELF_CONFIG_TOOL_NAMES.contains(&name)
}

/// Collections no datastore tool may read or write.
pub const PROTECTED_DATASTORE_COLLECTIONS: &[&str] = &[
    gents_protocol::schemas::EVAL_DEFINITION_NAME,
    gents_protocol::schemas::EVAL_RUN_NAME,
    gents_protocol::schemas::EVAL_TRIAL_NAME,
    gents_protocol::schemas::EVAL_VERDICT_NAME,
    gents_protocol::schemas::OPTIMIZATION_JOB_NAME,
    gents_protocol::schemas::PENDING_CHAT_SUBMISSION_NAME,
    gents_protocol::schemas::CLIENT_AUTHORED_SUBMISSION_NAME,
    gents_protocol::schemas::CLIENT_OUTBOX_SEQUENCE_NAME,
];

/// These collections require the workspace publication owner to stage native
/// parent relationships and the shared revision in the same transaction.
pub(crate) const WORKSPACE_DATASTORE_WRITE_PROTECTED: &[&str] = &[
    gents_protocol::schemas::WORKSPACE_ROOT_NAME,
    gents_protocol::schemas::REPOSITORY_PLACEMENT_NAME,
    gents_protocol::schemas::ISOLATED_WORKSPACE_NAME,
    gents_protocol::schemas::WORKSPACE_BINDING_NAME,
    gents_protocol::schemas::WORKSPACE_PLACEMENT_NAME,
    gents_protocol::schemas::WORKSPACE_RECEIPT_NAME,
];

pub(crate) fn reject_workspace_datastore_write(collection: &str) -> Result<()> {
    if WORKSPACE_DATASTORE_WRITE_PROTECTED.contains(&collection) {
        anyhow::bail!("collection {collection:?} requires the workspace publication owner");
    }
    Ok(())
}

/// Reject a collection a datastore create/query tool may never name. Sits
/// beside `validate_collection_identifier` rather than inside it: that check
/// lives in `gents-protocol` and is shared far beyond datastore surfaces.
pub fn reject_protected_collection_name(collection: &str) -> Result<()> {
    if PROTECTED_DATASTORE_COLLECTIONS.contains(&collection) {
        anyhow::bail!(
            "collection {collection:?} is protected and cannot be exposed through a datastore tool"
        );
    }
    Ok(())
}

/// `Documents.DatastoreProtection.writeDeclarationRefused`.
pub fn write_declaration_refused(protected: bool, managed: bool, mailbox: bool) -> bool {
    protected || (managed && !mailbox)
}

pub(crate) fn reject_managed_collection_name(collection: &str) -> Result<()> {
    let managed = gents_store::schema::catalog::is_runtime_collection(collection)
        || gents_protocol::schemas::is_replicated_protocol_collection(collection);
    if write_declaration_refused(
        PROTECTED_DATASTORE_COLLECTIONS.contains(&collection),
        managed,
        collection == gents_protocol::row::MAILBOX_COLLECTION,
    ) {
        anyhow::bail!(
            "collection {collection:?} is managed by Gents; a write tool declares application collections only"
        );
    }
    Ok(())
}

/// Reject a declared write/query tool name that collides with a built-in,
/// a `cli_tool_names` entry, or another runtime-provided tool.
pub(crate) fn reject_tool_name_surface_collisions(
    field: &str,
    index: usize,
    tool_name: &str,
    role: &str,
    cli_tool_names: &rapidhash::RapidHashSet<&str>,
    additional_tool_names: &rapidhash::RapidHashSet<&str>,
) -> Result<()> {
    let name = tool_name.trim();
    if is_reserved_builtin_tool_name(tool_name) {
        return Err(anyhow::anyhow!(
            "{field}[{index}] tool_name {name:?} collides with a built-in tool; declared {role} must use a unique name"
        ));
    }
    if cli_tool_names.contains(name) {
        return Err(anyhow::anyhow!(
            "{field}[{index}] tool_name {name:?} collides with a CLI entry in the same Tools document; each tool must have a unique name"
        ));
    }
    if additional_tool_names.contains(name) {
        return Err(anyhow::anyhow!(
            "{field}[{index}] tool_name {name:?} collides with another runtime-provided tool; each tool must have a unique name"
        ));
    }
    Ok(())
}

/// Refusal for a model-supplied value on a runtime-filled field. It names the
/// declaring surface entry because the fix belongs to whoever configured it,
/// not to the calling model.
pub fn runtime_filled_refusal(
    kind: &str,
    field: &str,
    tool_name: &str,
    surface_id: Option<&str>,
    fill: &WriteToolFieldFill,
) -> String {
    let recovery = surface_recovery(tool_name, surface_id);
    match fill {
        WriteToolFieldFill::Literal(value) => format!(
            "{kind} `{field}` is fixed by the surface and must not be supplied to tool `{tool_name}`. The surface fixes this field to {value}. For a caller-supplied value, remove fill from this field. {recovery}"
        ),
        WriteToolFieldFill::Correlation => format!(
            "{kind} `{field}` is runtime-filled and must not be supplied to tool `{tool_name}`. The runtime uses the request/trigger correlation ID. For a caller-supplied value, remove fill from this field. {recovery}"
        ),
        WriteToolFieldFill::SourceField(name) => format!(
            "{kind} `{field}` is runtime-filled and must not be supplied to tool `{tool_name}`. The runtime uses trigger document field {name:?}. For a caller-supplied value, remove fill from this field. {recovery}"
        ),
    }
}

pub fn undeclared_field_refusal(
    kind: &str,
    field: &str,
    tool_name: &str,
    surface_id: Option<&str>,
    allowed: &[&str],
) -> String {
    let (label, contract) = match kind {
        "filter" => (
            "filter",
            "Query fields selects returned columns; filter_fields declares filter arguments.",
        ),
        "update" => (
            "field",
            "Update fields declares writable arguments and key_fields (or _docID) selects the document. Schema fields are not inherited.",
        ),
        other => (
            other,
            "Create fields declares writable arguments; omitted or empty fields permits none. Schema fields are not inherited.",
        ),
    };
    format!(
        "{label} `{field}` is not permitted by tool `{tool_name}`. Allowed {label} arguments: {allowed:?}. {contract} To expose this argument, add {{\"name\":{field:?}}} to the declaration. {}",
        surface_recovery(tool_name, surface_id)
    )
}

fn surface_recovery(tool_name: &str, surface_id: Option<&str>) -> String {
    let read = match surface_id {
        Some(surface) => format!("Edit surface {surface:?}, entry {tool_name:?}."),
        None => format!("Inspect the configuration declaring tool {tool_name:?}."),
    };
    format!(
        "{read} Changes take effect next request; retrying in this request uses the old definition."
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn workspace_datastore_create_tools_follow_the_model() {
        gents_lean_vocab::families::workspace_datastore_write_validation::replay(|case| {
            let declaration: super::WriteToolDecl = serde_json::from_value(serde_json::json!({
                "tool_name":"create_fixture", "collection":case.collection,
                "fields":[{"name":"workspace_id"}]
            }))
            .unwrap();
            declaration.validate().is_ok()
        });
    }

    #[test]
    fn protected_collection_declarations_follow_the_model() {
        gents_lean_vocab::families::datastore_protection_declaration::replay(|case| {
            super::reject_protected_collection_name(&case.collection)
                .is_err_and(|error| format!("{error:#}").contains("protected"))
        });
    }

    #[test]
    fn write_declaration_refusal_follows_the_model() {
        gents_lean_vocab::families::documents_datastore_protection_write_declaration_refused::replay(
            |case| super::write_declaration_refused(case.protected, case.managed, case.mailbox),
        );
    }

    #[test]
    fn a_write_tool_declares_no_collection_gents_manages_but_the_mailbox() {
        let managed = gents_store::schema::catalog::runtime_collection_names().chain(
            gents_protocol::schemas::REPLICATED_PROTOCOL_COLLECTION_NAMES
                .iter()
                .copied(),
        );
        for collection in managed {
            let refused = super::reject_managed_collection_name(collection);
            assert_eq!(
                refused.is_err(),
                collection != gents_protocol::row::MAILBOX_COLLECTION,
                "{collection}"
            );
        }
        assert!(super::reject_managed_collection_name("Notes").is_ok());
    }

    #[test]
    fn eval_and_optimization_collections_are_never_exposed() {
        for name in super::PROTECTED_DATASTORE_COLLECTIONS {
            let error = super::reject_protected_collection_name(name).unwrap_err();
            assert!(format!("{error:#}").contains("protected"), "{error:#}");
        }
        for name in [
            gents_protocol::schemas::EVAL_DEFINITION_NAME,
            gents_protocol::schemas::EVAL_RUN_NAME,
            gents_protocol::schemas::EVAL_TRIAL_NAME,
            gents_protocol::schemas::EVAL_VERDICT_NAME,
            gents_protocol::schemas::OPTIMIZATION_JOB_NAME,
        ] {
            assert!(
                super::PROTECTED_DATASTORE_COLLECTIONS.contains(&name),
                "{name}"
            );
        }
        assert!(super::reject_protected_collection_name("Notes").is_ok());
        assert!(
            super::PROTECTED_DATASTORE_COLLECTIONS
                .iter()
                .all(|name| gents_protocol::schemas::ALL_COLLECTION_NAMES.contains(name)),
            "every protected name must be a registered collection"
        );
    }
}
