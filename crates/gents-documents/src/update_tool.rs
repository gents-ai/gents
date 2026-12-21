use anyhow::Result;

use crate::write_tool::{
    is_scalar_literal, reject_managed_collection_name, reject_protected_collection_name,
    reject_tool_name_surface_collisions, reject_workspace_datastore_write, WriteToolField,
    WriteToolFieldFill, WriteToolOutputObligation,
};

/// Reserved target argument name for `_docID`-addressed update tools.
pub const DOC_ID_ARG: &str = "_docID";

/// A declarative, schema-bounded, ACP-governed document-update tool. Each
/// declaration becomes one runtime `BoundedUpdateTool` that updates one
/// existing document (found by `_docID` when `key_fields` is absent/empty, or
/// by a unique `key_fields` match), writes only declared non-key `fields`,
/// never creates, never deletes, and defers authorization strictly to DefraDB
/// ACP.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct UpdateToolDecl {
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
    /// Optional lookup key fields; when absent or empty, the tool exposes a
    /// required `_docID` string argument instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub key_fields: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub output_obligation: Option<WriteToolOutputObligation>,
}

impl<'de> serde::Deserialize<'de> for UpdateToolDecl {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Raw {
            #[serde(default)]
            kind: Option<String>,
            tool_name: String,
            collection: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            fields: Vec<WriteToolField>,
            #[serde(default)]
            key_fields: Option<Vec<String>>,
            #[serde(default)]
            output_obligation: Option<WriteToolOutputObligation>,
        }
        let raw = Raw::deserialize(deserializer)?;
        if let Some(kind) = raw.kind.as_deref() {
            let kind = kind.trim();
            if !kind.is_empty() && kind != "update" {
                return Err(serde::de::Error::custom(format!(
                    "update tool kind must be \"update\", got {kind:?}"
                )));
            }
        }
        let key_fields = raw
            .key_fields
            .filter(|keys| !keys.is_empty())
            .map(|keys| keys.iter().map(|key| key.trim().to_string()).collect());
        Ok(Self {
            tool_name: raw.tool_name.trim().to_string(),
            collection: raw.collection.trim().to_string(),
            description: raw.description,
            fields: raw.fields,
            key_fields,
            output_obligation: raw.output_obligation,
        })
    }
}

impl UpdateToolDecl {
    pub fn effective_key_fields(&self) -> &[String] {
        self.key_fields
            .as_deref()
            .filter(|keys| !keys.is_empty())
            .unwrap_or(&[])
    }

    pub fn targets_by_doc_id(&self) -> bool {
        self.effective_key_fields().is_empty()
    }

    pub fn is_key_field(&self, name: &str) -> bool {
        self.effective_key_fields().iter().any(|key| key == name)
    }

    pub fn writable_fields(&self) -> impl Iterator<Item = &WriteToolField> {
        self.fields
            .iter()
            .filter(|field| !self.is_key_field(&field.name))
    }

    /// Validate the declaration once for every registration and execution path.
    pub fn validate(&self) -> Result<()> {
        if self.tool_name.trim().is_empty() {
            anyhow::bail!("tool_name must be non-empty");
        }
        gents_store::graphql::validate_collection_identifier(&self.collection).map_err(
            |error| anyhow::anyhow!("invalid collection {:?}: {error}", self.collection),
        )?;
        reject_protected_collection_name(&self.collection)?;
        reject_managed_collection_name(&self.collection)?;
        if self.collection == gents_protocol::row::MAILBOX_COLLECTION {
            anyhow::bail!(
                "MailboxItem requires the dedicated stamped mailbox tool and cannot use an update surface entry"
            );
        }
        reject_workspace_datastore_write(&self.collection)?;
        anyhow::ensure!(
            !self.fields.is_empty(),
            "update tool {:?} must declare at least one writable field",
            self.tool_name
        );
        let mut seen_fields = rapidhash::RapidHashSet::default();
        for (index, field) in self.fields.iter().enumerate() {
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
            if name == DOC_ID_ARG {
                anyhow::bail!(
                    "field[{index}] {DOC_ID_ARG} is the document identity and cannot be declared as a writable field"
                );
            }
            if !seen_fields.insert(name) {
                anyhow::bail!(
                    "duplicate field name {:?}; each UpdateToolDecl field must have a unique name",
                    name
                );
            }
            if matches!(
                field.fill,
                Some(WriteToolFieldFill::Correlation | WriteToolFieldFill::Literal(_))
            ) && field.required
            {
                anyhow::bail!(
                    "field[{index}] {:?} is runtime-filled and cannot be required",
                    field.name
                );
            }
            if let Some(WriteToolFieldFill::SourceField(source_field)) = &field.fill {
                gents_store::graphql::validate_graphql_name(source_field).map_err(|error| {
                    anyhow::anyhow!(
                        "field[{index}] has invalid source_field {source_field:?}: {error}"
                    )
                })?;
            }
            if let Some(WriteToolFieldFill::Literal(value)) = &field.fill {
                anyhow::ensure!(
                    is_scalar_literal(value),
                    "field[{index}] {:?} literal fill must be a scalar string, number, or boolean",
                    field.name
                );
            }
            if name == "requester_did" && field.fill.is_none() {
                anyhow::bail!(
                    "field[{index}] requester_did is node identity and must be runtime-filled"
                );
            }
        }
        let keys = self.effective_key_fields();
        for (index, key) in keys.iter().enumerate() {
            let trimmed = key.trim();
            anyhow::ensure!(!trimmed.is_empty(), "key_fields[{index}] must be non-empty");
            gents_store::graphql::validate_graphql_name(trimmed).map_err(|error| {
                anyhow::anyhow!("key_fields[{index}] {key:?} is not a GraphQL name: {error}")
            })?;
            anyhow::ensure!(
                trimmed != DOC_ID_ARG,
                "key_fields[{index}] must not name {DOC_ID_ARG}; omit key_fields to target by {DOC_ID_ARG}"
            );
            anyhow::ensure!(
                trimmed != crate::SIGNER_FIELD,
                "key_fields[{index}] must not name {}",
                crate::SIGNER_FIELD
            );
            anyhow::ensure!(
                !keys[..index].contains(key),
                "key_fields[{index}] {key:?} is named twice"
            );
        }
        anyhow::ensure!(
            self.writable_fields().next().is_some(),
            "update tool {:?} must declare at least one writable field that is not in key_fields",
            self.tool_name
        );
        Ok(())
    }

    pub fn is_well_formed(&self) -> bool {
        self.validate().is_ok()
    }

    pub fn output_obligation_is_well_formed(&self) -> bool {
        self.output_obligation.as_ref().is_none_or(|obligation| {
            obligation.minimum_writes > 0
                && obligation.expected_count_field.as_ref().is_none_or(|name| {
                    self.fields.iter().any(|field| {
                        field.name == *name
                            && (field.required || self.is_key_field(&field.name))
                            && field.fill.is_none()
                    }) || self.effective_key_fields().iter().any(|key| {
                        key == name && !self.fields.iter().any(|field| field.name == *key)
                    })
                })
        })
    }
}

pub(crate) fn validate_update_tool_declarations(
    decls: &[UpdateToolDecl],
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
                "update_tools[{i}] (tool {:?}) is malformed: {error}",
                decl.tool_name
            )
        })?;
        if !decl.output_obligation_is_well_formed() {
            return Err(anyhow::anyhow!(
                "update_tools[{i}] (tool {:?}) output_obligation.minimum_writes must be greater than zero and output_obligation.expected_count_field, when present, must name a required model-provided field",
                decl.tool_name
            ));
        }
        reject_tool_name_surface_collisions(
            "update_tools",
            i,
            &decl.tool_name,
            "update tools",
            &cli_tool_names,
            &additional_tool_names,
        )?;
        if !seen_tool_names.insert(decl.tool_name.trim()) {
            return Err(anyhow::anyhow!(
                "update_tools has a duplicate tool_name {:?}; each declared update tool must have a unique tool_name",
                decl.tool_name.trim()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_declarations_follow_the_datastore_update_model() {
        gents_lean_vocab::families::datastore_write_update_declaration::replay::<String>(|case| {
            let fields = case
                .fields
                .iter()
                .map(|field| WriteToolField {
                    name: field.name.clone(),
                    required: field.required,
                    fill: match field.fill.as_str() {
                        "caller" => None,
                        "correlation" => Some(WriteToolFieldFill::Correlation),
                        "source_field" => Some(WriteToolFieldFill::SourceField(field.name.clone())),
                        "literal" => {
                            Some(WriteToolFieldFill::Literal(serde_json::json!("approved")))
                        }
                        other => panic!("unknown fill {other}"),
                    },
                })
                .collect();
            let decl = UpdateToolDecl {
                tool_name: "update_ticket".into(),
                collection: case.collection.clone(),
                description: String::new(),
                fields,
                key_fields: (!case.keys.is_empty()).then(|| case.keys.clone()),
                output_obligation: None,
            };
            decl.validate().is_ok()
        });
    }
}
