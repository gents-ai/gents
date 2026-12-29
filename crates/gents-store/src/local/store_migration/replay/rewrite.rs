use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use schema::{CollectionVersion, FieldKind, ScalarKind};
use serde_json::{Map, Value};

use super::ResolvedDoc;
use crate::local::store_migration::catalog::{edges_for_collection, Collection, ReplayPhase};

pub(super) fn collect_json_str_keys(value: &Value, keys: &[&str], out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if keys.contains(&k.as_str()) {
                    if let Some(s) = v.as_str() {
                        if !s.is_empty() {
                            out.push(s.to_owned());
                        }
                    }
                } else {
                    collect_json_str_keys(v, keys, out);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_json_str_keys(item, keys, out);
            }
        }
        _ => {}
    }
}

pub(super) fn remap_json_str_keys(
    value: &mut Value,
    keys: &[&str],
    remap: &RapidHashMap<String, String>,
) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if keys.contains(&k.as_str()) {
                    if let Some(old_id) = v.as_str() {
                        if let Some(new_id) = remap.get(old_id) {
                            *v = Value::String(new_id.clone());
                        }
                    }
                } else {
                    remap_json_str_keys(v, keys, remap);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                remap_json_str_keys(item, keys, remap);
            }
        }
        _ => {}
    }
}

pub(super) fn prepare_phase1_input(
    entry: &ResolvedDoc,
    cv: &CollectionVersion,
    remap: &RapidHashMap<String, String>,
) -> (Map<String, Value>, Map<String, Value>, Option<Value>) {
    let mut field_kinds: RapidHashMap<&str, &FieldKind> = RapidHashMap::new();
    for field in &cv.fields {
        if field.name == "_docID" || field.name == "_version" {
            continue;
        }
        match field.kind {
            FieldKind::Scalar(ScalarKind::None) => continue,
            FieldKind::Scalar(_) | FieldKind::ScalarArray(_) => {
                field_kinds.insert(field.name.as_str(), &field.kind);
            }
            _ => continue,
        }
    }

    let phase1_fk_fields: RapidHashSet<&str> = edges_for_collection(entry.doc.collection)
        .filter(|edge| edge.phase == ReplayPhase::Phase1Immutable)
        .map(|edge| edge.field)
        .collect();
    let phase2_fk_fields: RapidHashSet<&str> = edges_for_collection(entry.doc.collection)
        .filter(|edge| edge.phase == ReplayPhase::Phase2Mutable)
        .map(|edge| edge.field)
        .collect();

    let mut create_input = Map::new();
    let mut deferred_fields = Map::new();
    let mut deferred_terminal = None;

    for (name, raw_val) in &entry.doc.fields {
        let Some(kind) = field_kinds.get(name.as_str()) else {
            continue;
        };
        if raw_val.is_null() {
            continue;
        }
        if phase2_fk_fields.contains(name.as_str())
            || (entry.doc.collection == Collection::Trigger && name == "last_fired_source_doc_id")
        {
            deferred_fields.insert(name.clone(), raw_val.clone());
            continue;
        }
        if entry.doc.collection == Collection::AgentRequest && name == "terminal_output" {
            deferred_terminal = Some(raw_val.clone());
            continue;
        }

        let mut val = raw_val.clone();
        if matches!(kind, FieldKind::ScalarArray(_)) {
            if let Some(arr) = val.as_array() {
                if arr.is_empty() {
                    continue;
                }
            }
        }
        if phase1_fk_fields.contains(name.as_str()) {
            if let Some(old_id) = val.as_str() {
                if let Some(new_id) = remap.get(old_id) {
                    val = Value::String(new_id.clone());
                }
            }
        }
        match (entry.doc.collection, name.as_str()) {
            (Collection::AgentMessage, "publication" | "blocks") => {
                remap_json_str_keys(&mut val, &["tool_call_doc_id", "close_doc_id"], remap);
            }
            (Collection::AgentOutputSegment, "source" | "writer") => {
                remap_json_str_keys(&mut val, &["tool_call_doc_id"], remap);
            }
            (Collection::ToolFileChange, "file_changes") => {
                remap_json_str_keys(&mut val, &["tool_call_doc_id", "content_doc_id"], remap);
            }
            _ => {}
        }
        create_input.insert(name.clone(), val);
    }

    (create_input, deferred_fields, deferred_terminal)
}
