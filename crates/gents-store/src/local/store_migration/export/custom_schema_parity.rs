use std::collections::{BTreeMap, BTreeSet};

use schema::{
    CType, CollectionVersion, FieldDescription, FieldKind, IndexKind, ScalarArrayKind, ScalarKind,
    VectorIndexDescription,
};
use serde_json::Value;

use super::custom_schema_lookup::SchemaLookup;
use crate::local::store_migration::{Result, StoreMigrationError};

fn custom_err(collection: &str, reason: impl Into<String>) -> StoreMigrationError {
    StoreMigrationError::CustomCollection {
        collection: collection.to_owned(),
        reason: reason.into(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ComparableFieldKind {
    Scalar(ScalarKind),
    ScalarArray(ScalarArrayKind),
    Relation { target: String, is_array: bool },
}

fn comparable_kind(
    host: &CollectionVersion,
    field: &FieldDescription,
    lookup: &SchemaLookup,
) -> Result<ComparableFieldKind> {
    match &field.kind {
        FieldKind::Scalar(s) => Ok(ComparableFieldKind::Scalar(*s)),
        FieldKind::ScalarArray(a) => Ok(ComparableFieldKind::ScalarArray(*a)),
        FieldKind::Relation { is_array, .. }
        | FieldKind::SelfRef { is_array, .. }
        | FieldKind::Named { is_array, .. } => {
            let target = lookup
                .resolve_relation_target(host, &field.kind)
                .ok_or_else(|| {
                    custom_err(
                        &host.name,
                        format!(
                            "unable to resolve relation target for field {} ({:?})",
                            field.name, field.kind
                        ),
                    )
                })?;
            Ok(ComparableFieldKind::Relation {
                target: target.to_owned(),
                is_array: *is_array,
            })
        }
        other => Err(custom_err(
            &host.name,
            format!("unsupported field kind {other:?} on field {}", field.name),
        )),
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
    source_lookup: &SchemaLookup,
    staged_lookup: &SchemaLookup,
) -> Result<()> {
    let expected_resource = expected.policy.as_ref().map(|p| p.resource_name.as_str());
    let actual_resource = actual.policy.as_ref().map(|p| p.resource_name.as_str());
    if expected.name != actual.name
        || expected.is_branchable != actual.is_branchable
        || expected.retention_max_depth != actual.retention_max_depth
        || expected_resource != actual_resource
        || expected.collection_set.is_some() != actual.collection_set.is_some()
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
        let exp_kind = comparable_kind(expected, ef, source_lookup)?;
        let act_kind = comparable_kind(actual, af, staged_lookup)?;
        if exp_kind != act_kind
            || normalize_crdt(&ef.crdt_type) != normalize_crdt(&af.crdt_type)
            || ef.immutable != af.immutable
            || ef.relation_name != af.relation_name
            || ef.is_primary != af.is_primary
            || ef.policy_relation != af.policy_relation
            || !defaults_equivalent(&ef.default_value, &af.default_value)
        {
            return Err(custom_err(
                &expected.name,
                format!(
                    "field {name} diverged: source ({exp_kind:?}, {:?}, imm={}, rel={:?}, primary={}, pol_rel={:?}, def={:?}) vs staged ({act_kind:?}, {:?}, imm={}, rel={:?}, primary={}, pol_rel={:?}, def={:?})",
                    ef.crdt_type,
                    ef.immutable,
                    ef.relation_name,
                    ef.is_primary,
                    ef.policy_relation,
                    ef.default_value,
                    af.crdt_type,
                    af.immutable,
                    af.relation_name,
                    af.is_primary,
                    af.policy_relation,
                    af.default_value
                ),
            ));
        }
    }

    type OrderedIndexSig = (Vec<(String, bool)>, bool);
    let collect_ordered = |cv: &CollectionVersion| -> BTreeSet<OrderedIndexSig> {
        cv.indexes
            .iter()
            .filter(|i| !i.auto_generated && !i.fields.is_empty())
            .filter(|i| matches!(i.kind, None | Some(IndexKind::Ordered(_))))
            .map(|i| {
                let fields = i
                    .fields
                    .iter()
                    .map(|f| (f.name.clone(), f.descending))
                    .collect();
                (fields, i.resolved_unique())
            })
            .collect()
    };
    if collect_ordered(expected) != collect_ordered(actual) {
        return Err(custom_err(
            &expected.name,
            "registered custom collection ordered indexes diverged from source schema",
        ));
    }

    let collect_vector = |cv: &CollectionVersion| -> BTreeMap<String, Vec<VectorIndexDescription>> {
        let mut map: BTreeMap<String, Vec<VectorIndexDescription>> = BTreeMap::new();
        for index in &cv.indexes {
            if let Some(IndexKind::Vector(vec_desc)) = &index.kind {
                if let Some(field) = index.fields.first() {
                    map.entry(field.name.clone()).or_default().push(*vec_desc);
                }
            }
        }
        for list in map.values_mut() {
            list.sort_by_key(|v| serde_json::to_string(v).unwrap_or_default());
        }
        map
    };
    if collect_vector(expected) != collect_vector(actual) {
        return Err(custom_err(
            &expected.name,
            "registered custom collection vector indexes diverged from source schema",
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
