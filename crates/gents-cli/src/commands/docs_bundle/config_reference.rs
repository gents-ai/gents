//! JSON Schemas of what a user authors: a pack's `pack_config.json` and its
//! `manifest.json`, and each canonical configuration document they hold, as
//! the pack loader accepts them.

use gents_pack::pack::{
    authored_document_schema, authored_pack_config_schema, document_id, pack_manifest_schema,
};
use gents_store::collection::Collection;
use serde::Serialize;
use serde_json::Value;

pub(crate) struct ConfigDocument {
    pub(crate) id: String,
    pub(crate) schema: Value,
}

#[derive(Debug, Serialize)]
pub(crate) struct ConfigIndexEntry {
    pub(crate) id: String,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) schema: String,
}

impl ConfigDocument {
    fn new(id: impl Into<String>, schema: Value) -> Self {
        Self {
            id: id.into(),
            schema,
        }
    }

    pub(crate) fn index_entry(&self) -> ConfigIndexEntry {
        let text = |key: &str| {
            self.schema
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        ConfigIndexEntry {
            title: text("title"),
            description: text("description"),
            schema: format!("config/{}.schema.json", self.id),
            id: self.id.clone(),
        }
    }
}

/// The pack root first, then every canonical collection in apply order, then
/// the pack manifest.
pub(crate) fn config_reference() -> Vec<ConfigDocument> {
    let mut documents = Vec::with_capacity(Collection::ALL.len() + 2);
    documents.push(ConfigDocument::new(
        "pack_config",
        authored_pack_config_schema(),
    ));
    documents.extend(Collection::ALL.into_iter().map(|collection| {
        ConfigDocument::new(
            document_id(collection),
            authored_document_schema(collection),
        )
    }));
    documents.push(ConfigDocument::new("pack_manifest", pack_manifest_schema()));
    documents
}
