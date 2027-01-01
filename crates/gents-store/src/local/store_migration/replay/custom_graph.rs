use std::collections::{BTreeMap, BTreeSet};

use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use schema::{CollectionVersion, FieldKind, ScalarKind};

use super::ResolvedCustomCollection;
use crate::local::store_migration::export::{partner_relation_field, SchemaLookup, SpillStore};
use crate::local::store_migration::{Result, StoreMigrationError};

#[derive(Debug, Clone)]
pub(super) struct CustomFkSpec {
    pub(super) target_collection: String,
    pub(super) immutable: bool,
}

pub(super) fn custom_primary_fk_targets(
    cv: &CollectionVersion,
    lookup: &SchemaLookup,
) -> Result<RapidHashMap<String, CustomFkSpec>> {
    let mut targets = RapidHashMap::new();
    for field in &cv.fields {
        if !matches!(field.kind, FieldKind::Scalar(ScalarKind::DocID))
            || field.relation_name.is_none()
            || field.is_secondary_relation()
        {
            continue;
        }
        let Some(rel_field) = partner_relation_field(cv, field) else {
            continue;
        };
        let target = lookup
            .resolve_relation_target(cv, &rel_field.kind)
            .ok_or_else(|| StoreMigrationError::CustomCollection {
                collection: cv.name.clone(),
                reason: format!(
                    "unable to resolve target collection for FK field {}",
                    field.name
                ),
            })?;
        targets.insert(
            field.name.clone(),
            CustomFkSpec {
                target_collection: target.to_owned(),
                immutable: field.immutable,
            },
        );
    }
    Ok(targets)
}

pub(super) fn group_custom_collections(
    collections: &[ResolvedCustomCollection],
    lookup: &SchemaLookup,
) -> Vec<Vec<usize>> {
    let n = collections.len();
    if n == 0 {
        return Vec::new();
    }
    let name_to_idx: RapidHashMap<&str, usize> = collections
        .iter()
        .enumerate()
        .map(|(i, col)| (col.schema.name.as_str(), i))
        .collect();
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut by_set_id: RapidHashMap<&str, Vec<usize>> = RapidHashMap::new();

    for (idx, col) in collections.iter().enumerate() {
        for field in &col.schema.fields {
            if !field.kind.is_relation() {
                continue;
            }
            if let Some(target_name) = lookup.resolve_relation_target(&col.schema, &field.kind) {
                if let Some(&target_idx) = name_to_idx.get(target_name) {
                    if target_idx != idx {
                        adj[idx].insert(target_idx);
                        adj[target_idx].insert(idx);
                    }
                }
            }
        }
        if let Some(set) = col.schema.collection_set.as_ref() {
            by_set_id
                .entry(set.collection_set_id.as_str())
                .or_default()
                .push(idx);
        }
    }
    for members in by_set_id.values() {
        for pair in members.windows(2) {
            adj[pair[0]].insert(pair[1]);
            adj[pair[1]].insert(pair[0]);
        }
    }

    let mut visited = vec![false; n];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for start in 0..n {
        if visited[start] {
            continue;
        }
        let mut stack = vec![start];
        visited[start] = true;
        let mut group = Vec::new();
        while let Some(u) = stack.pop() {
            group.push(u);
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        group.sort_by(|&a, &b| collections[a].schema.name.cmp(&collections[b].schema.name));
        groups.push(group);
    }
    groups.sort_by(|a, b| {
        collections[a[0]]
            .schema
            .name
            .cmp(&collections[b[0]].schema.name)
    });
    groups
}

pub(super) fn topological_order_custom_collections(
    collections: &[ResolvedCustomCollection],
    lookup: &SchemaLookup,
) -> Result<Vec<usize>> {
    let n = collections.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let name_to_idx: RapidHashMap<&str, usize> = collections
        .iter()
        .enumerate()
        .map(|(i, col)| (col.schema.name.as_str(), i))
        .collect();
    let mut deps: Vec<RapidHashSet<usize>> = vec![RapidHashSet::new(); n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (idx, col) in collections.iter().enumerate() {
        let fk_targets = custom_primary_fk_targets(&col.schema, lookup)?;
        for spec in fk_targets.values() {
            if let Some(&target_idx) = name_to_idx.get(spec.target_collection.as_str()) {
                if target_idx != idx && deps[idx].insert(target_idx) {
                    dependents[target_idx].push(idx);
                }
            }
        }
    }

    let mut in_degree: Vec<usize> = deps.iter().map(RapidHashSet::len).collect();
    let mut ready: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.insert(collections[idx].schema.name.as_str(), idx);
        }
    }

    let mut ordered = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    while let Some((_, u)) = ready.pop_first() {
        ordered.push(u);
        placed[u] = true;
        for &v in &dependents[u] {
            in_degree[v] = in_degree[v].saturating_sub(1);
            if in_degree[v] == 0 && !placed[v] {
                ready.insert(collections[v].schema.name.as_str(), v);
            }
        }
    }

    if ordered.len() < n {
        let mut remaining: Vec<usize> = (0..n).filter(|&i| !placed[i]).collect();
        remaining.sort_by(|&a, &b| collections[a].schema.name.cmp(&collections[b].schema.name));
        ordered.extend(remaining);
    }
    Ok(ordered)
}

pub(super) fn order_self_referential_docs(
    col: &ResolvedCustomCollection,
    fk_targets: &RapidHashMap<String, CustomFkSpec>,
    spill: &SpillStore,
) -> Result<Vec<usize>> {
    let self_fields: Vec<&str> = fk_targets
        .iter()
        .filter(|(_, spec)| spec.target_collection == col.schema.name)
        .map(|(name, _)| name.as_str())
        .collect();
    let n = col.docs.len();
    if self_fields.is_empty() || n <= 1 {
        return Ok((0..n).collect());
    }

    let id_to_idx: RapidHashMap<&str, usize> = col
        .docs
        .iter()
        .enumerate()
        .map(|(i, doc)| (doc.doc.old_doc_id.as_str(), i))
        .collect();
    let mut in_degree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (idx, doc) in col.docs.iter().enumerate() {
        let fields = spill.read_fields(doc.doc.fields_spill)?;
        let mut doc_deps = RapidHashSet::new();
        for &fk in &self_fields {
            if let Some(target_id) = fields
                .get(fk)
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if let Some(&parent_idx) = id_to_idx.get(target_id) {
                    if parent_idx != idx && doc_deps.insert(parent_idx) {
                        in_degree[idx] += 1;
                        dependents[parent_idx].push(idx);
                    }
                }
            }
        }
    }

    let mut ready: BTreeSet<usize> = in_degree
        .iter()
        .enumerate()
        .filter_map(|(i, &deg)| (deg == 0).then_some(i))
        .collect();
    let mut ordered = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    while let Some(u) = ready.pop_first() {
        ordered.push(u);
        placed[u] = true;
        for &v in &dependents[u] {
            in_degree[v] = in_degree[v].saturating_sub(1);
            if in_degree[v] == 0 && !placed[v] {
                ready.insert(v);
            }
        }
    }
    for (idx, &is_placed) in placed.iter().enumerate() {
        if !is_placed {
            ordered.push(idx);
        }
    }
    Ok(ordered)
}
