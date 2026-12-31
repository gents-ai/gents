use gents_protocol::tool_names::DB_TOOL_NAME;
use serde_json::{json, Value};

use super::query::{
    collect_filter_field_keys, is_restricted_field, CollectionScope, DefraQueryParams,
};
use super::relation::{Observed, Shape};
use gents_store::config_client::schema_introspection::{CollectionSchema, SchemaField};

pub(crate) fn visible_fields<'a>(
    schema: &'a CollectionSchema,
    collection: &str,
) -> Vec<&'a SchemaField> {
    schema.visible_fields(|name| is_restricted_field(collection, name))
}

pub fn unknown_collection_message(collection: &str) -> String {
    unknown_collection_message_for(collection, true, true, None)
}

pub(crate) fn unknown_collection_message_for(
    collection: &str,
    has_schema: bool,
    holds_tools: bool,
    scope: Option<&CollectionScope>,
) -> String {
    format!(
        "collection {collection:?} does not exist; {}",
        super::command::collection_guidance(has_schema, holds_tools, scope)
    )
}

pub(crate) fn suggest_fields(invalid: &str, candidates: &[String]) -> Vec<String> {
    let threshold = (invalid.chars().count() / 2).max(2);
    let mut scored: Vec<(usize, &String)> = candidates
        .iter()
        .map(|c| (levenshtein(invalid, c), c))
        .filter(|(distance, _)| *distance > 0 && *distance <= threshold)
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().take(3).map(|(_, c)| c.clone()).collect()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut previous_diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous_diagonal + usize::from(ca != cb);
            previous_diagonal = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(previous_diagonal + 1);
        }
    }
    row[b.len()]
}

pub fn diagnose_failed_query(
    params: &DefraQueryParams,
    schema: Option<&CollectionSchema>,
    raw_errors: &str,
) -> String {
    let Some(schema) = schema else {
        return unknown_collection_message(&params.collection);
    };
    let known = schema.field_names();
    let visible: Vec<String> = visible_fields(schema, &params.collection)
        .iter()
        .map(|f| f.name.clone())
        .collect();

    let mut requested: Vec<String> = params.fields.clone();
    if let Some(filter) = params.filter.as_ref() {
        collect_filter_field_keys(filter, &mut requested);
    }
    let mut invalid: Vec<&str> = Vec::new();
    for field in &requested {
        if !known.contains(field.as_str()) && !invalid.contains(&field.as_str()) {
            invalid.push(field);
        }
    }
    if invalid.is_empty() {
        return raw_errors.to_string();
    }

    let clauses: Vec<String> = invalid
        .iter()
        .map(|field| {
            let suggestions = suggest_fields(field, &visible);
            if suggestions.is_empty() {
                format!("unknown field {field:?}")
            } else {
                let alternatives: Vec<String> =
                    suggestions.iter().map(|s| format!("{s:?}")).collect();
                format!(
                    "unknown field {field:?} (did you mean {}?)",
                    alternatives.join(" or ")
                )
            }
        })
        .collect();
    format!(
        "{clauses} on collection {collection:?}; queryable fields: [{fields}]. \
         Tip: call db with {{\"argv\":[\"query\",\"fields\"],\"options\":{{\"collection\":{collection:?}}}}} to list its fields",
        clauses = clauses.join("; "),
        collection = params.collection,
        fields = visible.join(", "),
    )
}

#[derive(Default)]
struct FieldIndexFlags {
    indexed: bool,
    unique: bool,
    fulltext: bool,
    encrypted: bool,
}

fn collect_visible_indexes(
    version: &Value,
    visible: &[String],
) -> (rapidhash::RapidHashMap<String, FieldIndexFlags>, Vec<Value>) {
    let mut flags: rapidhash::RapidHashMap<String, FieldIndexFlags> =
        rapidhash::RapidHashMap::default();
    let mut indexes = Vec::new();
    let is_visible = |name: &str| visible.iter().any(|field| field == name);

    for index in version["Indexes"].as_array().into_iter().flatten() {
        let Some(raw_fields) = index["Fields"].as_array() else {
            continue;
        };
        let field_names: Vec<&str> = raw_fields
            .iter()
            .filter_map(|field| field["Name"].as_str())
            .collect();
        if field_names.is_empty()
            || field_names.len() != raw_fields.len()
            || !field_names.iter().all(|name| is_visible(name))
        {
            continue;
        }
        let unique = index["Unique"].as_bool() == Some(true)
            || index["Ordered"]["Unique"].as_bool() == Some(true);
        for &name in &field_names {
            let entry = flags.entry(name.to_owned()).or_default();
            entry.indexed = true;
            if unique && field_names.len() == 1 {
                entry.unique = true;
            }
        }
        indexes.push(json!({
            "fields": field_names,
            "unique": unique,
        }));
    }

    for (key, kind) in [
        ("FullTextIndexes", "fulltext"),
        ("EncryptedIndexes", "encrypted"),
    ] {
        for index in version[key].as_array().into_iter().flatten() {
            let Some(name) = index["FieldName"].as_str() else {
                continue;
            };
            if !is_visible(name) {
                continue;
            }
            let entry = flags.entry(name.to_owned()).or_default();
            if kind == "fulltext" {
                entry.fulltext = true;
            } else {
                entry.encrypted = true;
            }
            indexes.push(json!({
                "fields": [name],
                "kind": kind,
            }));
        }
    }

    (flags, indexes)
}

pub(crate) fn discovery_payload(observed: &Observed, version: Option<&Value>) -> Value {
    let collection = observed.collection.as_str();
    let visible = observed.visible();
    let (index_flags, indexes) = version
        .map(|version| collect_visible_indexes(version, &visible))
        .unwrap_or_default();
    let fields: Vec<Value> = visible
        .iter()
        .map(|name| {
            let kind = observed.display(name).unwrap_or("unknown");
            let mut field = match observed.shape(name) {
                Some(Shape::One(target) | Shape::Many(target)) => {
                    json!({ "name": name, "type": kind, "relation": target })
                }
                _ => json!({ "name": name, "type": kind }),
            };
            if let Some(meta) = index_flags.get(name) {
                let obj = field.as_object_mut().expect("field entry is an object");
                if meta.indexed {
                    obj.insert("indexed".to_owned(), json!(true));
                }
                if meta.unique {
                    obj.insert("unique".to_owned(), json!(true));
                }
                if meta.fulltext {
                    obj.insert("fulltext".to_owned(), json!(true));
                }
                if meta.encrypted {
                    obj.insert("encrypted_index".to_owned(), json!(true));
                }
            }
            field
        })
        .collect();
    let names: Vec<&str> = visible
        .iter()
        .filter(|name| matches!(observed.shape(name), Some(Shape::Value { .. })))
        .map(String::as_str)
        .collect();
    let mut payload = json!({
        "collection": collection,
        "discovery": true,
        "field_count": fields.len(),
        "fields": fields,
        "note": "Restricted fields excluded. Read rows with next_call; read a relation's fields as relation.field.",
        "next_call": {"tool": DB_TOOL_NAME, "args": {"argv": ["query", "find"], "options": {"collection": collection, "fields": names}}},
    });
    if !indexes.is_empty() {
        payload["indexes"] = json!(indexes);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema_from(names_and_types: &[(&str, &str)]) -> CollectionSchema {
        CollectionSchema {
            fields: names_and_types
                .iter()
                .map(|(n, t)| SchemaField {
                    name: n.to_string(),
                    type_name: t.to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn suggestions_never_include_restricted_fields() {
        let schema = schema_from(&[("backend_id", "String"), ("auth", "JSON")]);
        let candidates: Vec<String> = visible_fields(&schema, "InferenceBackend")
            .iter()
            .map(|f| f.name.clone())
            .collect();
        assert!(suggest_fields("auths", &candidates).is_empty());
    }

    #[test]
    fn the_field_inventory_names_a_query_call_that_reads_the_visible_fields() {
        let scalar = |name: &str| json!({"kind": "SCALAR", "name": name, "ofType": null});
        let response = json!({"data": {"__type": {"fields": [
            {"name": "backend_id", "type": scalar("String")},
            {"name": "auth", "type": scalar("JSON")},
            {"name": "owner", "type": {"kind": "OBJECT", "name": "Node", "ofType": null}},
            {"name": "weights", "type": {"kind": "LIST", "name": null, "ofType": {"kind": "NON_NULL", "name": null, "ofType": scalar("Float32")}}},
        ]}}});
        let observed = super::super::relation::parse("InferenceBackend", &response).unwrap();
        let payload = discovery_payload(&observed, None);
        assert_eq!(payload["field_count"], 3);
        assert!(payload.get("count").is_none());
        assert_eq!(
            payload["next_call"],
            json!({"tool": "db", "args": {"argv": ["query", "find"], "options": {"collection": "InferenceBackend", "fields": ["backend_id", "weights"]}}})
        );
        assert_eq!(
            payload["fields"],
            json!([
                {"name": "backend_id", "type": "String"},
                {"name": "owner", "type": "Node", "relation": "Node"},
                {"name": "weights", "type": "[Float32!]"},
            ])
        );
        assert_eq!(
            payload["note"],
            "Restricted fields excluded. Read rows with next_call; read a relation's fields as relation.field."
        );
    }

    #[test]
    fn discovery_surfaces_visible_indexes_and_uniqueness_without_leaking_restricted_fields() {
        let scalar = |name: &str| json!({"kind": "SCALAR", "name": name, "ofType": null});
        let response = json!({"data": {"__type": {"fields": [
            {"name": "backend_id", "type": scalar("String")},
            {"name": "name", "type": scalar("String")},
            {"name": "auth", "type": scalar("JSON")},
        ]}}});
        let observed = super::super::relation::parse("InferenceBackend", &response).unwrap();
        let version = json!({
            "Indexes": [
                {"Fields": [{"Name": "backend_id"}], "Unique": true},
                {"Fields": [{"Name": "auth"}], "Unique": true},
                {"Fields": [{"Name": "backend_id"}, {"Name": "auth"}], "Unique": true},
                {"Fields": [{"Name": "backend_id"}, {"MissingName": true}], "Unique": false},
                {"Fields": [{"Name": "backend_id"}, {"Name": "name"}], "Unique": false}
            ],
            "FullTextIndexes": [
                {"FieldName": "name"},
                {"FieldName": "auth"}
            ],
            "EncryptedIndexes": [
                {"FieldName": "backend_id"},
                {"FieldName": "auth"}
            ]
        });
        let payload = discovery_payload(&observed, Some(&version));
        assert_eq!(payload["field_count"], 2);
        assert_eq!(
            payload["fields"],
            json!([
                {"name": "backend_id", "type": "String", "indexed": true, "unique": true, "encrypted_index": true},
                {"name": "name", "type": "String", "indexed": true, "fulltext": true},
            ])
        );
        assert_eq!(
            payload["indexes"],
            json!([
                {"fields": ["backend_id"], "unique": true},
                {"fields": ["backend_id", "name"], "unique": false},
                {"fields": ["name"], "kind": "fulltext"},
                {"fields": ["backend_id"], "kind": "encrypted"},
            ])
        );
    }
}
