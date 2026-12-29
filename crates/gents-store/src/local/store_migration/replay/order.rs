use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde_json::{Map, Value};

use super::parents::{non_empty, session_parent_id};
use super::rewrite::collect_json_str_keys;
use super::ResolvedDoc;
use crate::local::store_migration::attachments::{
    AttachmentExtractor, ExtractedAttachment, OutputSegmentStreams,
};
use crate::local::store_migration::catalog::{
    collection_tier, edges_for_collection, Collection, ReplayPhase,
};
use crate::local::store_migration::plan::{
    normalize_request_row, validate_request_input, UpgradePlan,
};
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) fn prepare_replay_batch(
    mut docs: Vec<ResolvedDoc>,
    plan: &UpgradePlan,
    nac_owner: &identity::Did,
) -> Result<(Vec<ResolvedDoc>, Vec<ExtractedAttachment>)> {
    let mut session_owners: RapidHashMap<String, String> = RapidHashMap::new();
    for entry in &docs {
        if entry.doc.collection == Collection::AgentSession {
            session_owners.insert(
                entry.doc.old_doc_id.clone(),
                entry.owner_did.as_str().to_owned(),
            );
        }
    }
    let streams = OutputSegmentStreams::from_segments(
        docs.iter()
            .filter(|e| e.doc.collection == Collection::AgentOutputSegment)
            .map(|e| (e.doc.old_doc_id.as_str(), &e.doc.fields)),
    );
    let mut extractor = AttachmentExtractor::new();
    for entry in &mut docs {
        if entry.doc.collection == Collection::AgentRequest {
            normalize_request_row(&mut entry.doc.fields)?;
            if plan.rewrites_inline_blobs_to_refs {
                if let Some(session_old_id) = session_parent_id(&entry.doc.fields) {
                    let attachment_owner = session_owners
                        .get(&session_old_id)
                        .map_or_else(|| nac_owner.as_str(), String::as_str)
                        .to_owned();
                    if let Some(input) = entry.doc.fields.get_mut("input") {
                        extractor.rewrite_request_input(
                            &session_old_id,
                            &attachment_owner,
                            input,
                        )?;
                    }
                }
            }
            if let Some(input) = entry.doc.fields.get("input") {
                validate_request_input(input)?;
            }
        }
        if entry.doc.collection == Collection::AgentMessage && plan.rewrites_inline_blobs_to_refs {
            if let Some(session_old_id) = session_parent_id(&entry.doc.fields) {
                let attachment_owner = session_owners
                    .get(&session_old_id)
                    .map_or_else(|| nac_owner.as_str(), String::as_str)
                    .to_owned();
                if let Some(blocks) = entry.doc.fields.get_mut("blocks") {
                    extractor.rewrite_message_blocks(
                        &session_old_id,
                        &attachment_owner,
                        blocks,
                        &streams,
                    )?;
                }
            }
        }
    }
    Ok((docs, extractor.into_attachments()))
}

fn collection_sub_rank(collection: Collection) -> u8 {
    match collection {
        Collection::Node => 0,
        Collection::Tenant => 1,
        Collection::Agent => 2,
        Collection::Network => 3,
        Collection::IsolatedWorkspace => 4,
        Collection::AgentMessage => 1,
        Collection::ToolFileContent => 1,
        Collection::ToolFileChange => 2,
        Collection::CompactionEntry | Collection::PruneEntry => 2,
        Collection::RenderedRequest | Collection::ProviderContextReduction => 3,
        _ => 5,
    }
}

pub(super) fn topological_sort_docs(docs: Vec<ResolvedDoc>) -> Result<Vec<ResolvedDoc>> {
    let n = docs.len();
    let mut id_to_idx: RapidHashMap<String, usize> = RapidHashMap::with_capacity(n);
    for (idx, entry) in docs.iter().enumerate() {
        id_to_idx.insert(entry.doc.old_doc_id.clone(), idx);
    }

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];

    for (idx, entry) in docs.iter().enumerate() {
        let mut deps = RapidHashSet::new();
        for edge in edges_for_collection(entry.doc.collection) {
            if edge.phase != ReplayPhase::Phase1Immutable {
                continue;
            }
            if let Some(ref_id) = non_empty(&entry.doc.fields, edge.field) {
                if let Some(&target_idx) = id_to_idx.get(ref_id) {
                    if target_idx != idx {
                        deps.insert(target_idx);
                    }
                }
            }
        }
        for rel in &entry.doc.relationships {
            if !matches!(
                rel.relation.as_str(),
                "parent" | "session" | "tenant_parent"
            ) {
                continue;
            }
            if let Some((_, rest)) = rel.subject.split_once(':') {
                let target_id = rest.split_once('#').map_or(rest, |(id, _)| id);
                if let Some(&target_idx) = id_to_idx.get(target_id) {
                    if target_idx != idx {
                        deps.insert(target_idx);
                    }
                }
            }
        }
        for ref_id in embedded_phase1_refs(entry.doc.collection, &entry.doc.fields) {
            if let Some(&target_idx) = id_to_idx.get(&ref_id) {
                if target_idx != idx {
                    deps.insert(target_idx);
                }
            }
        }
        in_degree[idx] = deps.len();
        for dep in deps {
            dependents[dep].push(idx);
        }
    }

    let mut heap: BinaryHeap<Reverse<(u64, u8, usize)>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            let col = docs[idx].doc.collection;
            heap.push(Reverse((
                collection_tier(col),
                collection_sub_rank(col),
                idx,
            )));
        }
    }

    let mut order = Vec::with_capacity(n);
    while let Some(Reverse((_, _, idx))) = heap.pop() {
        order.push(idx);
        for &next in &dependents[idx] {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                let col = docs[next].doc.collection;
                heap.push(Reverse((
                    collection_tier(col),
                    collection_sub_rank(col),
                    next,
                )));
            }
        }
    }

    if order.len() != n {
        return Err(StoreMigrationError::ImmutableDependencyCycle);
    }

    let mut slots: Vec<Option<ResolvedDoc>> = docs.into_iter().map(Some).collect();
    let mut sorted = Vec::with_capacity(n);
    for idx in order {
        if let Some(item) = slots[idx].take() {
            sorted.push(item);
        }
    }
    Ok(sorted)
}

fn embedded_phase1_refs(collection: Collection, fields: &Map<String, Value>) -> Vec<String> {
    let mut refs = Vec::new();
    match collection {
        Collection::AgentRequest => {
            if let Some(src) = non_empty(fields, "caused_by_source_doc_id") {
                refs.push(src.to_owned());
            }
            if let Some(input) = fields.get("input") {
                collect_json_str_keys(
                    input,
                    &[
                        "root_request_doc_id",
                        "slot_request_doc_id",
                        "replaces_request_doc_id",
                    ],
                    &mut refs,
                );
            }
        }
        Collection::TriggerFire | Collection::FireOutcome => {
            if let Some(src) = non_empty(fields, "source_doc_id") {
                refs.push(src.to_owned());
            }
        }
        Collection::CallbackInvocation => {
            if let Some(origin) = fields.get("origin") {
                collect_json_str_keys(origin, &["source_doc_id"], &mut refs);
            }
        }
        Collection::OwedDelivery => {
            if let Some(subj) = non_empty(fields, "subject_doc_id") {
                refs.push(subj.to_owned());
            }
        }
        Collection::AgentMessage => {
            if let Some(pub_val) = fields.get("publication") {
                collect_json_str_keys(pub_val, &["tool_call_doc_id", "close_doc_id"], &mut refs);
            }
            if let Some(blocks) = fields.get("blocks") {
                if let Some(closing) = blocks.get("closing_documents").and_then(Value::as_array) {
                    for id in closing.iter().filter_map(Value::as_str) {
                        refs.push(id.to_owned());
                    }
                }
                collect_json_str_keys(blocks, &["tool_call_doc_id", "close_doc_id"], &mut refs);
            }
        }
        Collection::AgentOutputSegment => {
            for key in ["source", "writer"] {
                if let Some(val) = fields.get(key) {
                    collect_json_str_keys(val, &["tool_call_doc_id"], &mut refs);
                }
            }
        }
        Collection::ToolFileChange => {
            if let Some(changes) = fields.get("file_changes") {
                collect_json_str_keys(changes, &["tool_call_doc_id", "content_doc_id"], &mut refs);
            }
        }
        Collection::CompactionEntry | Collection::PruneEntry => {
            if let Some(versions) = fields.get("source_message_versions") {
                collect_json_str_keys(versions, &["doc_id"], &mut refs);
            }
        }
        Collection::RenderedRequest => {
            if let Some(raw) = fields.get("request_json").and_then(Value::as_str) {
                if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                    collect_json_str_keys(&parsed, &["doc_id"], &mut refs);
                }
            }
        }
        Collection::ProviderContextReduction => {
            for key in [
                "source_boundary_json",
                "compacted_prefix_json",
                "retained_suffix_json",
                "checkpoint_messages_json",
            ] {
                if let Some(raw) = fields.get(key).and_then(Value::as_str) {
                    if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                        collect_json_str_keys(&parsed, &["doc_id", "request_doc_id"], &mut refs);
                    }
                }
            }
        }
        _ => {}
    }
    refs
}
