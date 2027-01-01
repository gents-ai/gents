use std::collections::BTreeMap;

use gents_protocol::schemas::HomePolicyIds;
use rapidhash::{RapidHashMap, RapidHashSet};
use schema::{CollectionVersion, FieldDescription, FieldKind, ScalarKind};

use super::custom_schema::collection_version_to_sdl;
use crate::local::store_migration::{Result, StoreMigrationError};

fn custom_err(collection: &str, reason: impl Into<String>) -> StoreMigrationError {
    StoreMigrationError::CustomCollection {
        collection: collection.to_owned(),
        reason: reason.into(),
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct SchemaLookup {
    by_id: RapidHashMap<String, String>,
    by_set: RapidHashMap<(String, i32), String>,
    names: RapidHashSet<String>,
}

impl SchemaLookup {
    pub(crate) fn from_versions<'a, I>(versions: I) -> Self
    where
        I: IntoIterator<Item = &'a CollectionVersion>,
    {
        let mut lookup = Self::default();
        for cv in versions {
            lookup.insert_version(cv);
        }
        lookup
    }

    pub(crate) fn insert_version(&mut self, cv: &CollectionVersion) {
        self.names.insert(cv.name.clone());
        self.by_id.insert(cv.name.clone(), cv.name.clone());
        if !cv.collection_id.is_empty() {
            self.by_id.insert(cv.collection_id.clone(), cv.name.clone());
        }
        if !cv.version_id.is_empty() {
            self.by_id.insert(cv.version_id.clone(), cv.name.clone());
        }
        if let Some(set) = cv.collection_set.as_ref() {
            self.by_set.insert(
                (set.collection_set_id.clone(), set.relative_id),
                cv.name.clone(),
            );
        }
    }

    pub(crate) fn insert_id_mapping(&mut self, id_or_name: impl Into<String>, name: String) {
        self.names.insert(name.clone());
        self.by_id.insert(id_or_name.into(), name);
    }

    pub(crate) fn resolve_relation_target<'a>(
        &'a self,
        host: &'a CollectionVersion,
        kind: &FieldKind,
    ) -> Option<&'a str> {
        match kind {
            FieldKind::Named { name, .. } => self.names.get(name.as_str()).map(String::as_str),
            FieldKind::Relation { collection_id, .. } => {
                self.by_id.get(collection_id.as_str()).map(String::as_str)
            }
            FieldKind::SelfRef { relative_id, .. } if relative_id.is_empty() => {
                Some(host.name.as_str())
            }
            FieldKind::SelfRef { relative_id, .. } => {
                let host_set = host.collection_set.as_ref()?;
                let rel_idx = relative_id.parse::<i32>().ok()?;
                self.by_set
                    .get(&(host_set.collection_set_id.clone(), rel_idx))
                    .map(String::as_str)
            }
            _ => None,
        }
    }
}

pub(crate) fn default_relation_name(from_type: &str, to_type: &str) -> String {
    let t1 = from_type.to_lowercase();
    let t2 = to_type.to_lowercase();
    if t1 < t2 {
        format!("{t1}_{t2}")
    } else {
        format!("{t2}_{t1}")
    }
}

pub(crate) fn partner_relation_field<'a>(
    cv: &'a CollectionVersion,
    fk_field: &FieldDescription,
) -> Option<&'a FieldDescription> {
    if !matches!(fk_field.kind, FieldKind::Scalar(ScalarKind::DocID))
        || fk_field.relation_name.is_none()
    {
        return None;
    }
    let rel_name = fk_field.name.strip_prefix('_')?.strip_suffix("ID")?;
    cv.field_by_name(rel_name).filter(|rel| {
        rel.kind.is_relation()
            && !rel.kind.is_array()
            && rel.relation_name == fk_field.relation_name
    })
}

pub(crate) fn partner_fk_field<'a>(
    cv: &'a CollectionVersion,
    rel_field: &FieldDescription,
) -> Option<&'a FieldDescription> {
    if !rel_field.kind.is_relation() || rel_field.kind.is_array() {
        return None;
    }
    let fk_name = CollectionVersion::relation_id_field_name(&rel_field.name);
    cv.field_by_name(&fk_name).filter(|fk| {
        matches!(fk.kind, FieldKind::Scalar(ScalarKind::DocID))
            && fk.relation_name == rel_field.relation_name
    })
}

pub(crate) fn validate_custom_schemas(
    custom_cvs: &[&CollectionVersion],
    lookup: &SchemaLookup,
    custom_policies: &BTreeMap<String, acp::Policy>,
) -> Result<()> {
    let custom_names: RapidHashSet<&str> = custom_cvs.iter().map(|cv| cv.name.as_str()).collect();
    let identity_policies: BTreeMap<String, String> = custom_policies
        .keys()
        .map(|id| (id.clone(), id.clone()))
        .collect();
    let empty_source = BTreeMap::new();
    let target_ids = HomePolicyIds::node_store();

    for cv in custom_cvs {
        if cv.collection_set.is_some() {
            for field in &cv.fields {
                if let FieldKind::SelfRef { relative_id, .. } = &field.kind {
                    if !relative_id.is_empty() {
                        let target = lookup
                            .resolve_relation_target(cv, &field.kind)
                            .ok_or_else(|| {
                                custom_err(
                                    &cv.name,
                                    format!(
                                        "collection_set field {} references missing relative_id {relative_id}",
                                        field.name
                                    ),
                                )
                            })?;
                        if !custom_names.contains(target) {
                            return Err(custom_err(
                                &cv.name,
                                format!(
                                    "collection_set field {} targets non-custom collection {target}",
                                    field.name
                                ),
                            ));
                        }
                    }
                }
            }
        }
        let _ =
            collection_version_to_sdl(cv, &empty_source, target_ids, &identity_policies, lookup)?;
    }
    Ok(())
}
