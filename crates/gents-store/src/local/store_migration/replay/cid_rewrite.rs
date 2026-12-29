use gents_protocol::file_changes::{StoredFileChanges, StoredFileImage};
use gents_protocol::transcript::{SourceBoundary, TranscriptFactRef};
use serde_json::Value;

use super::payload_rewrite::remap_json_typed_keys;
use super::remap::RemapTable;
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) fn rewrite_transcript_fact_refs(
    val: &mut Value,
    remap: &RemapTable,
    col: &str,
) -> Result<()> {
    let Ok(mut refs) = serde_json::from_value::<Vec<TranscriptFactRef>>(val.clone()) else {
        return Ok(());
    };
    for r in &mut refs {
        let new_id = remap.lookup_typed(
            &r.doc_id,
            Collection::AgentMessage,
            col,
            "source_message_versions",
        )?;
        let new_cid = remap.lookup_composite_cid(
            &r.doc_id,
            Collection::AgentMessage,
            col,
            "source_message_versions",
        )?;
        r.doc_id = new_id.to_owned();
        r.commit_cid = new_cid.to_owned();
    }
    *val = serde_json::to_value(refs)?;
    Ok(())
}

pub(super) fn rewrite_tool_file_changes(val: &mut Value, remap: &RemapTable) -> Result<()> {
    if let Ok(mut stored) = serde_json::from_value::<StoredFileChanges>(val.clone()) {
        if !stored.tool_call_doc_id.is_empty() {
            stored.tool_call_doc_id = remap
                .lookup_typed(
                    &stored.tool_call_doc_id,
                    Collection::AgentToolCall,
                    "ToolFileChange",
                    "file_changes.tool_call_doc_id",
                )?
                .to_owned();
        }
        for change in &mut stored.changes {
            if let Some(cid) = change.content_doc_id.as_deref().filter(|s| !s.is_empty()) {
                change.content_doc_id = Some(
                    remap
                        .lookup_typed(
                            cid,
                            Collection::ToolFileContent,
                            "ToolFileChange",
                            "file_changes.content_doc_id",
                        )?
                        .to_owned(),
                );
            }
            for image in [&mut change.before, &mut change.after] {
                if let StoredFileImage::File { version, .. } = image {
                    let Some(new_ver) = remap.tool_file_cids.get(version.as_str()) else {
                        return Err(StoreMigrationError::UnresolvedReference {
                            collection: "ToolFileChange".to_owned(),
                            field: "file_changes.version".to_owned(),
                            old_id: version.clone(),
                            expected_target: "ToolFileContent version CID".to_owned(),
                        });
                    };
                    *version = new_ver.clone();
                }
            }
        }
        *val = serde_json::to_value(stored)?;
        return Ok(());
    }
    remap_json_typed_keys(
        val,
        &[
            ("tool_call_doc_id", Collection::AgentToolCall),
            ("content_doc_id", Collection::ToolFileContent),
        ],
        remap,
        "ToolFileChange",
        "file_changes",
    )
}

pub(super) fn rewrite_manifest_blocks_json(
    raw: &str,
    remap: &RemapTable,
    col: &str,
    field: &str,
) -> Result<String> {
    let Ok(mut parsed) = serde_json::from_str::<Value>(raw) else {
        return Ok(raw.to_owned());
    };
    rewrite_manifest_entries_in_value(&mut parsed, remap, col, field)?;
    Ok(serde_json::to_string(&parsed)?)
}

fn rewrite_manifest_entries_in_value(
    val: &mut Value,
    remap: &RemapTable,
    col: &str,
    field: &str,
) -> Result<()> {
    match val {
        Value::Object(map) => {
            if map.contains_key("doc_id") && map.contains_key("field_commit_cid") {
                if let Some(old_id) = map.get("doc_id").and_then(Value::as_str).map(str::to_owned) {
                    let entry = remap
                        .docs
                        .get(&old_id)
                        .filter(|e| e.collection == Collection::RenderedRequestBlock)
                        .ok_or_else(|| StoreMigrationError::UnresolvedReference {
                            collection: col.to_owned(),
                            field: field.to_owned(),
                            old_id: old_id.clone(),
                            expected_target: "RenderedRequestBlock".to_owned(),
                        })?;
                    let new_cid = entry.payload_field_commit_cid.as_deref().ok_or_else(|| {
                        StoreMigrationError::UnresolvedReference {
                            collection: col.to_owned(),
                            field: field.to_owned(),
                            old_id: old_id.clone(),
                            expected_target: "RenderedRequestBlock payload commit CID".to_owned(),
                        }
                    })?;
                    map.insert("doc_id".to_owned(), Value::String(entry.new_doc_id.clone()));
                    map.insert(
                        "field_commit_cid".to_owned(),
                        Value::String(new_cid.to_owned()),
                    );
                }
            }
            for child in map.values_mut() {
                rewrite_manifest_entries_in_value(child, remap, col, field)?;
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                rewrite_manifest_entries_in_value(item, remap, col, field)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn rewrite_source_boundary_json(raw: &str, remap: &RemapTable) -> Result<String> {
    let Ok(mut boundary) = serde_json::from_str::<SourceBoundary>(raw) else {
        return Ok(raw.to_owned());
    };
    if !boundary.request_doc_id.is_empty() {
        let old_req = boundary.request_doc_id.clone();
        boundary.request_doc_id = remap
            .lookup_typed(
                &old_req,
                Collection::AgentRequest,
                "ProviderContextReduction",
                "source_boundary_json",
            )?
            .to_owned();
        if let Ok(cid) = remap.lookup_composite_cid(
            &old_req,
            Collection::AgentRequest,
            "ProviderContextReduction",
            "source_boundary_json",
        ) {
            boundary.request_commit_cid = cid.to_owned();
        }
    }
    if let Some(ref mut fact) = boundary.canonical_through {
        let old_msg = fact.doc_id.clone();
        fact.doc_id = remap
            .lookup_typed(
                &old_msg,
                Collection::AgentMessage,
                "ProviderContextReduction",
                "source_boundary_json",
            )?
            .to_owned();
        fact.commit_cid = remap
            .lookup_composite_cid(
                &old_msg,
                Collection::AgentMessage,
                "ProviderContextReduction",
                "source_boundary_json",
            )?
            .to_owned();
    }
    Ok(serde_json::to_string(&boundary)?)
}
