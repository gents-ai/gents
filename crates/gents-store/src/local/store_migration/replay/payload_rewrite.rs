use gents_protocol::output::rows::{authored_message_key, provider_message_key};
use gents_protocol::output::OutputSource;
use serde_json::{Map, Value};

use super::remap::RemapTable;
use crate::local::store_migration::catalog::{
    collection_disposition, Collection, CollectionDisposition,
};
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) fn remap_json_typed_keys(
    value: &mut Value,
    typed_keys: &[(&str, Collection)],
    remap: &RemapTable,
    src_col: &str,
    field: &str,
) -> Result<()> {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if let Some(&(_, expected)) = typed_keys.iter().find(|(key, _)| *key == k.as_str())
                {
                    if let Some(old_id) = v.as_str().filter(|s| !s.is_empty()) {
                        let new_id = remap.lookup_typed(old_id, expected, src_col, field)?;
                        *v = Value::String(new_id.to_owned());
                    }
                } else {
                    remap_json_typed_keys(v, typed_keys, remap, src_col, field)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                remap_json_typed_keys(item, typed_keys, remap, src_col, field)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn remap_json_any_keys(value: &mut Value, keys: &[&str], remap: &RemapTable) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if keys.contains(&k.as_str()) {
                    if let Some(old_id) = v.as_str().filter(|s| !s.is_empty()) {
                        if let Some(new_id) = remap.lookup_any(old_id) {
                            *v = Value::String(new_id.to_owned());
                        }
                    }
                } else {
                    remap_json_any_keys(v, keys, remap);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                remap_json_any_keys(item, keys, remap);
            }
        }
        _ => {}
    }
}

pub(super) fn rewrite_agent_message_blocks(val: &mut Value, remap: &RemapTable) -> Result<()> {
    if let Some(table) = val.as_object_mut() {
        if let Some(closing) = table
            .get_mut("closing_documents")
            .and_then(Value::as_array_mut)
        {
            for entry in closing.iter_mut() {
                if let Some(old_id) = entry.as_str().filter(|s| !s.is_empty()) {
                    let new_id = remap.lookup_typed(
                        old_id,
                        Collection::AgentOutputSegment,
                        "AgentMessage",
                        "blocks.closing_documents",
                    )?;
                    *entry = Value::String(new_id.to_owned());
                }
            }
            if let Some(blocks) = table.get_mut("blocks") {
                remap_json_typed_keys(
                    blocks,
                    &[("tool_call_doc_id", Collection::AgentToolCall)],
                    remap,
                    "AgentMessage",
                    "blocks",
                )?;
            }
            return Ok(());
        }
    }
    remap_json_typed_keys(
        val,
        &[
            ("tool_call_doc_id", Collection::AgentToolCall),
            ("close_doc_id", Collection::AgentOutputSegment),
        ],
        remap,
        "AgentMessage",
        "blocks",
    )
}

pub(super) fn rewrite_agent_message_key(
    fields: &mut Map<String, Value>,
    old_request_doc_id: Option<&str>,
    remap: &RemapTable,
) -> Result<()> {
    let Some(old_key) = fields
        .get("message_key")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(());
    };
    let Some(old_req) = old_request_doc_id.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let new_req = remap.lookup_typed(
        old_req,
        Collection::AgentRequest,
        "AgentMessage",
        "request_doc_id",
    )?;
    let authored_prefix = format!("authored:{old_req}:");
    if let Some(suffix) = old_key.strip_prefix(&authored_prefix) {
        let remapped_suffix = if let Some(folded_old) = suffix.strip_prefix("folded:") {
            if let Some(folded_new) = remap.lookup_any(folded_old) {
                format!("folded:{folded_new}")
            } else {
                suffix.to_owned()
            }
        } else {
            suffix.to_owned()
        };
        fields.insert(
            "message_key".to_owned(),
            Value::String(authored_message_key(new_req, &remapped_suffix)),
        );
        return Ok(());
    }
    let provider_prefix = format!("provider:{old_req}:");
    if let Some(encoded_source) = old_key.strip_prefix(&provider_prefix) {
        if let Ok(mut src_val) = serde_json::from_str::<Value>(encoded_source) {
            remap_json_typed_keys(
                &mut src_val,
                &[("tool_call_doc_id", Collection::AgentToolCall)],
                remap,
                "AgentMessage",
                "message_key",
            )?;
            if let Ok(source) = serde_json::from_value::<OutputSource>(src_val) {
                fields.insert(
                    "message_key".to_owned(),
                    Value::String(provider_message_key(new_req, &source)),
                );
            }
        }
    }
    Ok(())
}

pub(super) fn rewrite_output_segment_source_key(fields: &mut Map<String, Value>) {
    if let Some(source_val) = fields.get("source") {
        if let Ok(source) = serde_json::from_value::<OutputSource>(source_val.clone()) {
            fields.insert(
                "source_key".to_owned(),
                Value::String(source.canonical_key()),
            );
        }
    }
}

pub(super) fn rewrite_json_string_doc_ids(
    raw: &str,
    keys: &[&str],
    remap: &RemapTable,
) -> Result<String> {
    let Ok(mut parsed) = serde_json::from_str::<Value>(raw) else {
        return Ok(raw.to_owned());
    };
    remap_json_any_keys(&mut parsed, keys, remap);
    Ok(serde_json::to_string(&parsed)?)
}

pub(super) fn remap_polymorphic_source_id(
    old_id: &str,
    source_collection: Option<&str>,
    remap: &RemapTable,
    src_col: &str,
    field: &str,
) -> Result<String> {
    if old_id.is_empty() {
        return Ok(String::new());
    }
    if let Some(new_id) = remap.lookup_any(old_id) {
        return Ok(new_id.to_owned());
    }
    if let Some(target_name) = source_collection {
        if let Some(target_col) = Collection::from_sdl_name(target_name) {
            if collection_disposition(target_col) == CollectionDisposition::Durable {
                return Err(StoreMigrationError::UnresolvedReference {
                    collection: src_col.to_owned(),
                    field: field.to_owned(),
                    old_id: old_id.to_owned(),
                    expected_target: target_name.to_owned(),
                });
            }
        }
    }
    Ok(old_id.to_owned())
}
