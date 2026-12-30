use rapidhash::{HashMapExt, RapidHashMap};

use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::{Result, StoreMigrationError};

#[derive(Debug, Clone)]
pub(super) struct RemappedDoc {
    pub(super) collection: Collection,
    pub(super) new_doc_id: String,
    pub(super) composite_commit_cid: Option<String>,
    pub(super) payload_field_commit_cid: Option<String>,
}

#[derive(Default)]
pub(super) struct RemapTable {
    pub(super) docs: RapidHashMap<String, RemappedDoc>,
    pub(super) custom_docs: RapidHashMap<String, (String, String)>,
    pub(super) tool_file_cids: RapidHashMap<String, String>,
}

impl RemapTable {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            docs: RapidHashMap::with_capacity(cap),
            custom_docs: RapidHashMap::new(),
            tool_file_cids: RapidHashMap::new(),
        }
    }

    pub(super) fn lookup_typed(
        &self,
        old_id: &str,
        expected: Collection,
        src_collection: &str,
        field: &str,
    ) -> Result<&str> {
        match self.docs.get(old_id) {
            Some(entry) if entry.collection == expected => Ok(entry.new_doc_id.as_str()),
            _ => Err(StoreMigrationError::UnresolvedReference {
                collection: src_collection.to_owned(),
                field: field.to_owned(),
                old_id: old_id.to_owned(),
                expected_target: expected.sdl_name().to_owned(),
            }),
        }
    }

    pub(super) fn lookup_any(&self, old_id: &str) -> Option<&str> {
        self.docs
            .get(old_id)
            .map(|e| e.new_doc_id.as_str())
            .or_else(|| self.custom_docs.get(old_id).map(|(_, id)| id.as_str()))
    }

    pub(super) fn lookup_composite_cid(
        &self,
        old_id: &str,
        expected: Collection,
        src_collection: &str,
        field: &str,
    ) -> Result<&str> {
        match self.docs.get(old_id) {
            Some(entry) if entry.collection == expected => entry
                .composite_commit_cid
                .as_deref()
                .ok_or_else(|| StoreMigrationError::UnresolvedReference {
                    collection: src_collection.to_owned(),
                    field: field.to_owned(),
                    old_id: old_id.to_owned(),
                    expected_target: format!("{} commit CID", expected.sdl_name()),
                }),
            _ => Err(StoreMigrationError::UnresolvedReference {
                collection: src_collection.to_owned(),
                field: field.to_owned(),
                old_id: old_id.to_owned(),
                expected_target: expected.sdl_name().to_owned(),
            }),
        }
    }
}
