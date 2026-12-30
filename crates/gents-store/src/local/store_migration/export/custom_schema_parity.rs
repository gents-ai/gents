use std::collections::{BTreeMap, BTreeSet};

use schema::{CType, CollectionVersion, FieldDescription, IndexKind};
use serde_json::Value;

use crate::local::store_migration::{Result, StoreMigrationError};

fn custom_err(collection: &str, reason: impl Into<String>) -> StoreMigrationError {
    StoreMigrationError::CustomCollection {
        collection: collection.to_owned(),
        reason: reason.into(),
    }
}

fn normalize_crdt(c: &CType) -> CType {
    match c {
        CType::None => CType::LwwRegister,
        other => *other,
    }
}

fn defaults_equivalent(expected: &Option<Value>, actual: &Option<Value>) -> bool {
    match (expected, actual) {
        (None, None) => true,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (a, b) => a == b,
    }
}

pub(crate) fn verify_custom_schema_parity(
    expected: &CollectionVersion,
    actual: &CollectionVersion,
) -> Result<()> {
    if expected.name != actual.name
        || expected.is_branchable != actual.is_branchable
        || expected.retention_max_depth != actual.retention_max_depth
    {
        return Err(custom_err(
            &expected.name,
            "registered custom collection metadata diverged from source schema",
        ));
    }
    let exp_fields: BTreeMap<&str, &FieldDescription> = expected
        .fields
        .iter()
        .filter(|f| f.name != "_docID" && f.name != "_version")
        .map(|f| (f.name.as_str(), f))
        .collect();
    let act_fields: BTreeMap<&str, &FieldDescription> = actual
        .fields
        .iter()
        .filter(|f| f.name != "_docID" && f.name != "_version")
        .map(|f| (f.name.as_str(), f))
        .collect();
    if exp_fields.len() != act_fields.len() {
        return Err(custom_err(
            &expected.name,
            format!(
                "field count diverged: source {}, staged {}",
                exp_fields.len(),
                act_fields.len()
            ),
        ));
    }
    for (name, ef) in &exp_fields {
        let Some(af) = act_fields.get(name) else {
            return Err(custom_err(
                &expected.name,
                format!("missing field {name} in staged schema"),
            ));
        };
        if ef.kind != af.kind
            || normalize_crdt(&ef.crdt_type) != normalize_crdt(&af.crdt_type)
            || ef.immutable != af.immutable
            || !defaults_equivalent(&ef.default_value, &af.default_value)
        {
            return Err(custom_err(
                &expected.name,
                format!(
                    "field {name} diverged: source ({:?}, {:?}, imm={}, def={:?}) vs staged ({:?}, {:?}, imm={}, def={:?})",
                    ef.kind,
                    ef.crdt_type,
                    ef.immutable,
                    ef.default_value,
                    af.kind,
                    af.crdt_type,
                    af.immutable,
                    af.default_value
                ),
            ));
        }
    }
    type IndexSig = (Vec<(String, bool)>, bool);
    let collect_indexes = |cv: &CollectionVersion| -> BTreeSet<IndexSig> {
        cv.indexes
            .iter()
            .filter(|i| !i.auto_generated && !i.fields.is_empty())
            .filter(|i| !matches!(i.kind, Some(IndexKind::FullText(_))))
            .map(|i| {
                let fields = i
                    .fields
                    .iter()
                    .map(|f| (f.name.clone(), f.descending))
                    .collect();
                (fields, i.unique)
            })
            .collect()
    };
    if collect_indexes(expected) != collect_indexes(actual) {
        return Err(custom_err(
            &expected.name,
            "registered custom collection indexes diverged from source schema",
        ));
    }
    let collect_ft = |cv: &CollectionVersion| -> BTreeMap<String, (String, u64, u64)> {
        cv.fulltext_indexes
            .iter()
            .map(|ft| {
                (
                    ft.field_name.clone(),
                    (ft.language.clone(), ft.k1.to_bits(), ft.b.to_bits()),
                )
            })
            .collect()
    };
    if collect_ft(expected) != collect_ft(actual) {
        return Err(custom_err(
            &expected.name,
            "registered custom collection fulltext indexes diverged from source schema",
        ));
    }
    Ok(())
}
