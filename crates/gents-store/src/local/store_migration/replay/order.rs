use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde_json::{Map, Value};

use super::rewrite::collect_json_str_keys;
use super::ResolvedDoc;
use crate::local::store_migration::attachments::{AttachmentExtractor, ExtractedAttachment};
use crate::local::store_migration::catalog::{
    collection_tier, edges_for_collection, Collection, ReplayPhase,
};
use crate::local::store_migration::plan::{normalize_request_row, UpgradePlan};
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
    let mut extractor = AttachmentExtractor::new();
    for entry in &mut docs {
        if entry.doc.collection == Collection::AgentRequest {
            normalize_request_row(&mut entry.doc.fields);
            if plan.rewrites_inline_blobs_to_refs {
                if let Some(session_old_id) = entry
                    .doc
                    .fields
                    .get("_filed_underID")
                    .or_else(|| entry.doc.fields.get("session_doc_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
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
        }
        if entry.doc.collection == Collection::AgentMessage && plan.rewrites_inline_blobs_to_refs {
            if let Some(session_old_id) = entry
                .doc
                .fields
                .get("_filed_underID")
                .or_else(|| entry.doc.fields.get("session_doc_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
            {
                let attachment_owner = session_owners
                    .get(&session_old_id)
                    .map_or_else(|| nac_owner.as_str(), String::as_str)
                    .to_owned();
                if let Some(blocks) = entry.doc.fields.get_mut("blocks") {
                    extractor.rewrite_message_blocks(&session_old_id, &attachment_owner, blocks)?;
                }
            }
        }
    }
    Ok((docs, extractor.into_attachments()))
}

/// Backfills missing parent-ID relation fields introduced in later lineages
/// (and moves `ExternalImportCursor` from `sessions` to `agent_children`).
pub(super) fn synthesize_parent_links(docs: &mut [ResolvedDoc], plan: &UpgradePlan) {
    let mut node_by_did: RapidHashMap<String, String> = RapidHashMap::new();
    let mut single_node_id: Option<String> = None;
    let mut agent_by_did: RapidHashMap<String, String> = RapidHashMap::new();
    let mut session_agent: RapidHashMap<String, String> = RapidHashMap::new();

    for entry in docs.iter() {
        match entry.doc.collection {
            Collection::Node => {
                if let Some(did) = entry.doc.fields.get("node_did").and_then(Value::as_str) {
                    node_by_did.insert(did.to_owned(), entry.doc.old_doc_id.clone());
                }
                if single_node_id.is_none() {
                    single_node_id = Some(entry.doc.old_doc_id.clone());
                }
            }
            Collection::Agent => {
                if let Some(did) = entry.doc.fields.get("agent_did").and_then(Value::as_str) {
                    agent_by_did.insert(did.to_owned(), entry.doc.old_doc_id.clone());
                }
            }
            _ => {}
        }
    }
    for entry in docs.iter() {
        if entry.doc.collection == Collection::AgentSession {
            let agent_id = entry
                .doc
                .fields
                .get("_agentID")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    entry
                        .doc
                        .fields
                        .get("agent_did")
                        .and_then(Value::as_str)
                        .and_then(|did| agent_by_did.get(did))
                        .cloned()
                });
            if let Some(id) = agent_id {
                session_agent.insert(entry.doc.old_doc_id.clone(), id);
            }
        }
    }

    for entry in docs.iter_mut() {
        for edge in edges_for_collection(entry.doc.collection) {
            if !edge.acp_parent {
                continue;
            }
            let already_set = entry
                .doc
                .fields
                .get(edge.field)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if already_set {
                continue;
            }
            let synthesized = match edge.field {
                "_nodeID" => entry
                    .doc
                    .fields
                    .get("node_did")
                    .and_then(Value::as_str)
                    .and_then(|did| node_by_did.get(did))
                    .cloned()
                    .or_else(|| single_node_id.clone()),
                "_agentID" => entry
                    .doc
                    .fields
                    .get("_filed_underID")
                    .or_else(|| entry.doc.fields.get("session_doc_id"))
                    .and_then(Value::as_str)
                    .and_then(|sid| session_agent.get(sid))
                    .or_else(|| {
                        entry
                            .doc
                            .fields
                            .get("agent_did")
                            .and_then(Value::as_str)
                            .and_then(|did| agent_by_did.get(did))
                    })
                    .cloned(),
                "_filed_underID" => entry
                    .doc
                    .fields
                    .get("session_doc_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                "_requestID" => entry
                    .doc
                    .fields
                    .get("request_doc_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                "_controlID" => entry
                    .doc
                    .fields
                    .get("command_doc_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                _ => None,
            };
            if let Some(parent_id) = synthesized {
                entry
                    .doc
                    .fields
                    .insert(edge.field.to_owned(), Value::String(parent_id));
            }
        }
        if plan.moves_external_import_cursor
            && entry.doc.collection == Collection::ExternalImportCursor
        {
            entry.doc.fields.remove("_filed_underID");
            entry
                .doc
                .relationships
                .retain(|rel| !(rel.relation == "parent" && rel.subject.starts_with("sessions:")));
        }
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
            if let Some(ref_id) = entry.doc.fields.get(edge.field).and_then(Value::as_str) {
                if let Some(&target_idx) = id_to_idx.get(ref_id) {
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

    let mut heap: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            heap.push(Reverse((collection_tier(docs[idx].doc.collection), idx)));
        }
    }

    let mut order = Vec::with_capacity(n);
    while let Some(Reverse((_, idx))) = heap.pop() {
        order.push(idx);
        for &next in &dependents[idx] {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                heap.push(Reverse((collection_tier(docs[next].doc.collection), next)));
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
        Collection::AgentMessage => {
            if let Some(pub_val) = fields.get("publication") {
                collect_json_str_keys(pub_val, &["tool_call_doc_id", "close_doc_id"], &mut refs);
            }
            if let Some(blocks) = fields.get("blocks") {
                collect_json_str_keys(blocks, &["tool_call_doc_id", "close_doc_id"], &mut refs);
            }
        }
        Collection::AgentOutputSegment => {
            if let Some(source) = fields.get("source") {
                collect_json_str_keys(source, &["tool_call_doc_id"], &mut refs);
            }
            if let Some(writer) = fields.get("writer") {
                collect_json_str_keys(writer, &["tool_call_doc_id"], &mut refs);
            }
        }
        Collection::ToolFileChange => {
            if let Some(changes) = fields.get("file_changes") {
                collect_json_str_keys(changes, &["tool_call_doc_id", "content_doc_id"], &mut refs);
            }
        }
        _ => {}
    }
    refs
}
