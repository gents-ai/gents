use anyhow::Result;

use crate::write_tool::{
    reject_tool_name_surface_collisions, validate_write_collection, validate_write_fields,
    WriteToolField, WriteToolOutputObligation,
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
    #[cfg_attr(feature = "schema-gen", schemars(length(min = 1)))]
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
        #[serde(deny_unknown_fields)]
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
        validate_write_collection(&self.tool_name, &self.collection)?;
        if self.collection == gents_protocol::row::MAILBOX_COLLECTION {
            anyhow::bail!(
                "MailboxItem requires the dedicated stamped mailbox tool and cannot use an update surface entry"
            );
        }
        anyhow::ensure!(
            !self.fields.is_empty(),
            "update tool {:?} must declare at least one writable field",
            self.tool_name
        );
        validate_write_fields(&self.fields, true, true)?;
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
    use crate::write_tool::{WriteToolDecl, WriteToolFieldFill};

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

    #[test]
    fn literal_cannot_forge_requester_did_on_write_or_update() {
        let field = WriteToolField {
            name: "requester_did".into(),
            required: false,
            fill: Some(WriteToolFieldFill::Literal(serde_json::json!(
                "did:key:zForged"
            ))),
        };
        let write_decl = WriteToolDecl {
            tool_name: "create_item".into(),
            collection: "Item".into(),
            description: String::new(),
            fields: vec![field.clone()],
            output_obligation: None,
            key_fields: None,
            notification: None,
        };
        assert!(write_decl.validate().is_err());

        let update_decl = UpdateToolDecl {
            tool_name: "update_item".into(),
            collection: "Item".into(),
            description: String::new(),
            fields: vec![field],
            key_fields: None,
            output_obligation: None,
        };
        assert!(update_decl.validate().is_err());
    }

    #[test]
    fn update_decl_rejects_untrimmed_duplicate_keys_and_unknown_fields() {
        let decl = UpdateToolDecl {
            tool_name: "update_item".into(),
            collection: "Item".into(),
            description: String::new(),
            fields: vec![WriteToolField {
                name: "status".into(),
                required: false,
                fill: None,
            }],
            key_fields: Some(vec!["slug".into(), " slug ".into()]),
            output_obligation: None,
        };
        assert!(decl.validate().is_err());

        let unknown = serde_json::from_value::<UpdateToolDecl>(serde_json::json!({
            "kind": "update",
            "tool_name": "update_item",
            "collection": "Item",
            "fields": [{"name": "status"}],
            "filter_fields": []
        }));
        assert!(unknown.is_err());

        let tools: crate::Tools = serde_json::from_value(serde_json::json!({
            "node_did": "did:key:owner",
            "tools_id": "t1",
            "integrations": {
                "plugins": [{
                    "plugin": "pack/tool@1.0.0",
                    "input_fields": [{
                        "name": "mode",
                        "fill": {"literal": 42}
                    }]
                }]
            }
        }))
        .unwrap();
        assert!(tools.validate_stored().is_err());
    }
}
