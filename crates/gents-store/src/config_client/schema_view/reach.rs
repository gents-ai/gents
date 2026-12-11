//! The collections a view's source query reads, from the catalog DefraDB
//! plans it against.

use schema::{CollectionVersion, FieldDescription, QuerySource};
use serde_json::{Map, Value};

use super::{ReachedCollection, ViewSource, ViewStorage};

const GROUP_SELECTIONS: [&str; 2] = ["GROUP", "_group"];
const ALIAS_CONDITIONS: &str = "_alias";

/// The source query a view or a downsample is filled from.
pub(super) fn stored_source(collection: &CollectionVersion) -> Option<&QuerySource> {
    collection
        .query
        .as_ref()
        .or(collection.downsample_source.as_ref())
}

pub(super) fn has_policy(collection: &CollectionVersion) -> bool {
    collection.policy.is_some() || collection.policy_cid.is_some()
}

fn active<'c>(live: &'c [CollectionVersion], name_or_id: &str) -> Option<&'c CollectionVersion> {
    live.iter().find(|collection| {
        collection.is_active
            && (collection.name == name_or_id || collection.collection_id == name_or_id)
    })
}

/// The relation field of `collection` a selection or filter key `name` reads
/// another collection through.
///
/// External premise (pinned DefraDB `apply_secondary_id_joins`): besides the
/// relation's own name, `_<relation>ID` joins the related collection when
/// that collection, not this one, stores the relation; on the storing side it
/// is a field of the document read.
fn relation<'c>(collection: &'c CollectionVersion, name: &str) -> Option<&'c FieldDescription> {
    let related = |name: &str| {
        collection
            .field_by_name(name)
            .filter(|field| field.kind.is_relation())
    };
    related(name).or_else(|| {
        let held_elsewhere = name.strip_prefix('_')?.strip_suffix("ID")?;
        related(held_elsewhere).filter(|field| !field.is_primary)
    })
}

/// Where a relation field of `parent` leads among `live`, as a superset of
/// DefraDB's own resolution.
///
/// External premise (pinned DefraDB `resolve_relation_target_collection`): an
/// empty target is `parent` itself; otherwise the target is the collection
/// with that ID or name, and failing that some other collection holding a
/// field of the same relation name.
fn relation_targets(
    parent: &CollectionVersion,
    field: &FieldDescription,
    live: &[CollectionVersion],
) -> Vec<String> {
    let Some(target) = field.kind.relation_collection_id() else {
        return Vec::new();
    };
    if target.is_empty() {
        return vec![parent.name.clone()];
    }
    if let Some(found) = active(live, target) {
        return vec![found.name.clone()];
    }
    let related: Vec<String> = live
        .iter()
        .filter(|other| other.is_active && other.name != parent.name)
        .filter(|other| {
            field.relation_name.is_some()
                && other
                    .fields
                    .iter()
                    .any(|theirs| theirs.relation_name == field.relation_name)
        })
        .map(|other| other.name.clone())
        .collect();
    if related.is_empty() {
        vec![target.to_owned()]
    } else {
        related
    }
}

fn items<'v>(value: &'v Value, key: &str) -> impl Iterator<Item = &'v Value> {
    value[key].as_array().into_iter().flatten()
}

fn conditions(holder: &Value) -> Option<&Map<String, Value>> {
    holder["Filter"]["Conditions"].as_object()
}

struct Reach<'c> {
    live: &'c [CollectionVersion],
    reached: Vec<(String, bool)>,
}

impl<'c> Reach<'c> {
    /// Records a read of `name`, and of what every read of it reads in turn:
    /// the parent of a generated chunk collection and a view's own source.
    fn read(&mut self, name: &str, behind_copy: bool) {
        match self.reached.iter_mut().find(|(known, _)| known == name) {
            Some((_, copied)) if *copied || !behind_copy => return,
            Some((_, copied)) => *copied = true,
            None => self.reached.push((name.to_owned(), behind_copy)),
        }
        let Some(collection) = active(self.live, name) else {
            return;
        };
        if let Some(parent) = &collection.chunk_of {
            self.read(&parent.collection, behind_copy);
        }
        if let Some(source) = stored_source(collection) {
            self.query(
                &source.query,
                behind_copy || ViewStorage::of(collection).copies_source(),
            );
        }
    }

    fn query(&mut self, select: &Value, behind_copy: bool) {
        let name = select["Name"].as_str().unwrap_or_default();
        self.read(name, behind_copy);
        if let Some(collection) = active(self.live, name) {
            self.selection(select, collection, behind_copy);
        }
    }

    fn related(
        &mut self,
        collection: &'c CollectionVersion,
        name: &str,
        behind_copy: bool,
    ) -> Vec<&'c CollectionVersion> {
        let Some(field) = relation(collection, name) else {
            return Vec::new();
        };
        let live = self.live;
        relation_targets(collection, field, live)
            .into_iter()
            .filter_map(|target| {
                self.read(&target, behind_copy);
                active(live, &target)
            })
            .collect()
    }

    fn selection(&mut self, select: &Value, collection: &'c CollectionVersion, behind_copy: bool) {
        for field in items(select, "Fields") {
            let name = field["Name"].as_str().unwrap_or_default();
            if GROUP_SELECTIONS.contains(&name) {
                self.selection(field, collection, behind_copy);
            }
            for target in self.related(collection, name, behind_copy) {
                self.selection(field, target, behind_copy);
            }
            for aggregated in items(field, "Targets") {
                let host = aggregated["HostName"].as_str().unwrap_or_default();
                for target in self.related(collection, host, behind_copy) {
                    if let Some(child) = aggregated["ChildName"].as_str() {
                        self.related(target, child, behind_copy);
                    }
                    if let Some(filter) = conditions(aggregated) {
                        self.conditions(filter, &[], target, behind_copy);
                    }
                }
            }
        }
        if let Some(filter) = conditions(select) {
            let fields: Vec<&Value> = items(select, "Fields").collect();
            self.conditions(filter, &fields, collection, behind_copy);
        }
    }

    /// Follows the relations a filter over `collection` names. A key that is
    /// no field of `collection` is an operator, whose operands are conditions
    /// over the same collection; `_alias` names the selection's own `fields`.
    fn conditions(
        &mut self,
        conditions: &Map<String, Value>,
        fields: &[&Value],
        collection: &'c CollectionVersion,
        behind_copy: bool,
    ) {
        for (key, value) in conditions {
            if key == ALIAS_CONDITIONS {
                for (alias, nested) in value.as_object().into_iter().flatten() {
                    let aliased = fields
                        .iter()
                        .find(|field| field["Alias"].as_str() == Some(alias))
                        .and_then(|field| field["Name"].as_str())
                        .unwrap_or(alias);
                    self.condition(aliased, nested, fields, collection, behind_copy);
                }
            } else {
                self.condition(key, value, fields, collection, behind_copy);
            }
        }
    }

    fn condition(
        &mut self,
        key: &str,
        value: &Value,
        fields: &[&Value],
        collection: &'c CollectionVersion,
        behind_copy: bool,
    ) {
        if relation(collection, key).is_some() {
            for target in self.related(collection, key, behind_copy) {
                if let Some(nested) = value.as_object() {
                    self.conditions(nested, &[], target, behind_copy);
                }
            }
        } else if collection.field_by_name(key).is_none() {
            let operands = match value {
                Value::Array(operands) => operands.iter().collect(),
                operand => vec![operand],
            };
            for nested in operands.into_iter().filter_map(Value::as_object) {
                self.conditions(nested, fields, collection, behind_copy);
            }
        }
    }
}

/// Every collection a view with source query `source` reads, its root first,
/// each with whether an existing view on the way already holds a copy of it
/// (Lean `SchemaView.behindCopy`).
///
/// External premise (pinned DefraDB `build_view_plan`, `chunk_read_check`):
/// a view reads its source collection and each collection behind a relation
/// its stored query selects, aggregates over or filters on, from the query's
/// `Name`, `Fields`, aggregate `Targets` and `Filter.Conditions`; a read of a
/// generated chunk collection is checked against its parent; and a read of a
/// view or a downsample reads that collection's own `Query` or
/// `DownsampleSource`.
pub(super) fn reach(source: &Value, live: &[CollectionVersion]) -> Vec<ReachedCollection> {
    let mut reach = Reach {
        live,
        reached: Vec::new(),
    };
    reach.query(source, false);
    reach
        .reached
        .into_iter()
        .map(|(name, behind_copy)| match active(live, &name) {
            Some(collection) => ReachedCollection {
                source: if crate::schema::catalog::is_runtime_collection(&collection.name) {
                    ViewSource::Runtime
                } else {
                    ViewSource::Application
                },
                has_policy: has_policy(collection),
                behind_copy,
                name,
            },
            None => ReachedCollection {
                name,
                source: ViewSource::Unknown,
                has_policy: false,
                behind_copy,
            },
        })
        .collect()
}
