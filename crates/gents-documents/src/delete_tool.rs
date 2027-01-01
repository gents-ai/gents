use anyhow::Result;

use crate::update_tool::DOC_ID_ARG;
use crate::write_tool::{
    reject_tool_name_surface_collisions, validate_write_collection, validate_write_fields,
    WriteToolField,
};

/// A declarative, schema-bounded, ACP-governed document-delete tool. Each
/// declaration becomes one runtime `BoundedDeleteTool` that deletes at most
/// one existing document (found by `_docID` when `key_fields` is absent/empty,
/// or by a unique `key_fields` match with optional runtime/literal fills in
/// `fields`), and defers authorization strictly to DefraDB ACP.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct DeleteToolDecl {
    pub tool_name: String,
    pub collection: String,
    #[cfg_attr(feature = "typescript", ts(as = "Option<String>", optional))]
    pub description: String,
    /// Optional lookup key fields; when absent or empty, the tool exposes a
    /// required `_docID` string argument instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub key_fields: Option<Vec<String>>,
    /// Optional fill declarations configuring runtime (`correlation`,
    /// `source_field`) or `literal` fills for declared `key_fields`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<WriteToolField>>", optional)
    )]
    pub fields: Vec<WriteToolField>,
}

#[cfg(feature = "schema-gen")]
impl schemars::JsonSchema for DeleteToolDecl {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "DeleteToolDecl".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let field = generator.subschema_for::<WriteToolField>();
        schemars::json_schema!({
            "type": "object",
            "description": "A declarative, schema-bounded, ACP-governed document-delete tool. Each declaration becomes one runtime `BoundedDeleteTool` that deletes at most one existing document (found by `_docID` when `key_fields` is absent/empty, or by a unique `key_fields` match with optional runtime/literal fills in `fields`), and defers authorization strictly to DefraDB ACP.",
            "properties": {
                "kind": {
                    "type": ["string", "null"]
                },
                "tool_name": {
                    "type": "string"
                },
                "collection": {
                    "type": "string"
                },
                "description": {
                    "default": "",
                    "type": "string"
                },
                "key_fields": {
                    "description": "Optional lookup key fields; when absent or empty, the tool exposes a required `_docID` string argument instead.",
                    "type": ["array", "null"],
                    "items": {
                        "type": "string"
                    }
                },
                "fields": {
                    "default": [],
                    "description": "Optional fill declarations configuring runtime (`correlation`, `source_field`) or `literal` fills for declared `key_fields`.",
                    "type": "array",
                    "items": field
                }
            },
            "required": ["tool_name", "collection"],
            "additionalProperties": false
        })
    }
}

impl<'de> serde::Deserialize<'de> for DeleteToolDecl {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default)]
            kind: Option<String>,
            tool_name: String,
            collection: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            key_fields: Option<Vec<String>>,
            #[serde(default)]
            fields: Vec<WriteToolField>,
        }
        let raw = Raw::deserialize(deserializer)?;
        if let Some(kind) = raw.kind.as_deref() {
            let kind = kind.trim();
            if !kind.is_empty() && kind != "delete" {
                return Err(serde::de::Error::custom(format!(
                    "delete tool kind must be \"delete\", got {kind:?}"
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
            key_fields,
            fields: raw.fields,
        })
    }
}

impl DeleteToolDecl {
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

    pub fn validate(&self) -> Result<()> {
        validate_write_collection(&self.tool_name, &self.collection)?;
        let keys = self.effective_key_fields();
        let mut seen_keys = rapidhash::RapidHashSet::default();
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
                seen_keys.insert(trimmed),
                "key_fields[{index}] {key:?} is named twice"
            );
        }
        validate_write_fields(&self.fields, true, true)?;
        for (index, field) in self.fields.iter().enumerate() {
            anyhow::ensure!(
                self.is_key_field(field.name.trim()),
                "delete tool {:?} field[{index}] {:?} is not in key_fields; delete fields only configure declared key_fields",
                self.tool_name,
                field.name
            );
        }
        Ok(())
    }

    pub fn is_well_formed(&self) -> bool {
        self.validate().is_ok()
    }
}

pub(crate) fn validate_delete_tool_declarations(
    decls: &[DeleteToolDecl],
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
                "delete_tools[{i}] (tool {:?}) is malformed: {error}",
                decl.tool_name
            )
        })?;
        reject_tool_name_surface_collisions(
            "delete_tools",
            i,
            &decl.tool_name,
            "delete tools",
            &cli_tool_names,
            &additional_tool_names,
        )?;
        if !seen_tool_names.insert(decl.tool_name.trim()) {
            return Err(anyhow::anyhow!(
                "delete_tools has a duplicate tool_name {:?}; each declared delete tool must have a unique tool_name",
                decl.tool_name.trim()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write_tool::WriteToolFieldFill;

    #[test]
    fn delete_declarations_follow_the_datastore_delete_model() {
        gents_lean_vocab::families::datastore_write_delete_declaration::replay::<String>(|case| {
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
                            Some(WriteToolFieldFill::Literal(serde_json::json!("archived")))
                        }
                        other => panic!("unknown fill {other}"),
                    },
                })
                .collect();
            let decl = DeleteToolDecl {
                tool_name: "delete_ticket".into(),
                collection: case.collection.clone(),
                description: String::new(),
                key_fields: (!case.keys.is_empty()).then(|| case.keys.clone()),
                fields,
            };
            decl.validate().is_ok()
        });
    }

    #[test]
    fn delete_decl_rejects_unknown_fields_and_non_key_fields() {
        let unknown = serde_json::from_value::<DeleteToolDecl>(serde_json::json!({
            "kind": "delete",
            "tool_name": "delete_item",
            "collection": "Item",
            "filter_fields": []
        }));
        assert!(unknown.is_err());

        let non_key_field = DeleteToolDecl {
            tool_name: "delete_item".into(),
            collection: "Item".into(),
            description: String::new(),
            key_fields: None,
            fields: vec![WriteToolField {
                name: "status".into(),
                required: false,
                fill: None,
            }],
        };
        assert!(non_key_field.validate().is_err());

        let duplicate_key = DeleteToolDecl {
            tool_name: "delete_item".into(),
            collection: "Item".into(),
            description: String::new(),
            key_fields: Some(vec!["slug".into(), " slug ".into()]),
            fields: Vec::new(),
        };
        assert!(duplicate_key.validate().is_err());
    }
}
