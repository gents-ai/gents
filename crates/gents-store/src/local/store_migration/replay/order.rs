use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};

use super::parents::session_parent_id_from_meta;
use super::ResolvedDoc;
use crate::local::store_migration::attachments::{
    AttachmentExtractor, ExtractedAttachment, OutputSegmentStreams,
};
use crate::local::store_migration::catalog::{collection_tier, Collection};
use crate::local::store_migration::export::SpillStore;
use crate::local::store_migration::plan::{
    normalize_request_row, validate_request_input, UpgradePlan,
};
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) fn prepare_replay_batch(
    mut docs: Vec<ResolvedDoc>,
    plan: &UpgradePlan,
    nac_owner: &identity::Did,
    spill: &mut SpillStore,
) -> Result<(Vec<ResolvedDoc>, Vec<ExtractedAttachment>)> {
    let mut session_owners: RapidHashMap<String, String> = RapidHashMap::new();
    if plan.rewrites_inline_blobs_to_refs {
        for entry in &docs {
            if entry.doc.collection == Collection::AgentSession {
                session_owners.insert(
                    entry.doc.old_doc_id.clone(),
                    entry.owner_did.as_str().to_owned(),
                );
            }
        }
    }

    let mut extractor = AttachmentExtractor::new();
    for entry in &mut docs {
        if entry.doc.collection != Collection::AgentRequest {
            continue;
        }
        let mut fields = spill.read_fields(entry.doc.fields_spill)?;
        let before = fields.clone();
        normalize_request_row(&mut fields)?;
        if plan.rewrites_inline_blobs_to_refs {
            if let Some(session_old_id) = session_parent_id_from_meta(&entry.doc.meta) {
                let attachment_owner = session_owners
                    .get(&session_old_id)
                    .map_or_else(|| nac_owner.as_str(), String::as_str)
                    .to_owned();
                if let Some(input) = fields.get_mut("input") {
                    extractor.rewrite_request_input(&session_old_id, &attachment_owner, input)?;
                }
            }
        }
        if let Some(input) = fields.get("input") {
            validate_request_input(input)?;
        }
        if fields != before {
            entry.doc.fields_spill = spill.append_fields(entry.doc.collection as u32, &fields)?;
        }
    }

    if plan.rewrites_inline_blobs_to_refs {
        let mut segment_rows = Vec::new();
        for entry in &docs {
            if entry.doc.collection == Collection::AgentOutputSegment {
                let fields = spill.read_fields(entry.doc.fields_spill)?;
                segment_rows.push((entry.doc.old_doc_id.clone(), fields));
            }
        }
        let streams = OutputSegmentStreams::from_segments(
            segment_rows
                .iter()
                .map(|(id, fields)| (id.as_str(), fields)),
        );
        drop(segment_rows);
        for entry in &mut docs {
            if entry.doc.collection != Collection::AgentMessage {
                continue;
            }
            if let Some(session_old_id) = session_parent_id_from_meta(&entry.doc.meta) {
                let attachment_owner = session_owners
                    .get(&session_old_id)
                    .map_or_else(|| nac_owner.as_str(), String::as_str)
                    .to_owned();
                let mut fields = spill.read_fields(entry.doc.fields_spill)?;
                let before = fields.clone();
                if let Some(blocks) = fields.get_mut("blocks") {
                    extractor.rewrite_message_blocks(
                        &session_old_id,
                        &attachment_owner,
                        blocks,
                        &streams,
                    )?;
                }
                if fields != before {
                    entry.doc.fields_spill =
                        spill.append_fields(entry.doc.collection as u32, &fields)?;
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
        Collection::AgentSession => 0,
        Collection::AgentRequest => 0,
        Collection::AgentToolCall => 1,
        Collection::AgentOutputSegment | Collection::ToolFileContent => 0,
        Collection::AgentMessage => 1,
        Collection::ToolFileChange => 2,
        Collection::CompactionEntry | Collection::PruneEntry => 2,
        Collection::RenderedRequest | Collection::ProviderContextReduction => 3,
        _ => 5,
    }
}

fn actor_class_rank(class: crate::local::store_migration::deployment::ActorClass) -> u8 {
    use crate::local::store_migration::deployment::ActorClass;
    match class {
        ActorClass::User => 0,
        ActorClass::Node => 1,
        ActorClass::ManagedAgent => 2,
        ActorClass::ExternalActor => 3,
    }
}

pub(super) fn topological_sort_docs(docs: Vec<ResolvedDoc>) -> Result<Vec<ResolvedDoc>> {
    let n = docs.len();
    let mut id_to_idx: RapidHashMap<String, usize> = RapidHashMap::with_capacity(n);
    let mut owner_rank_map: RapidHashMap<(String, u8), usize> = RapidHashMap::new();
    let mut owner_ranks: Vec<usize> = Vec::with_capacity(n);
    for (idx, entry) in docs.iter().enumerate() {
        id_to_idx.insert(entry.doc.old_doc_id.clone(), idx);
        let key = (
            entry.owner_did.as_str().to_owned(),
            actor_class_rank(entry.actor_class),
        );
        let next_rank = owner_rank_map.len();
        let rank = *owner_rank_map.entry(key).or_insert(next_rank);
        owner_ranks.push(rank);
    }

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];

    for (idx, entry) in docs.iter().enumerate() {
        let mut deps = RapidHashSet::new();
        for ref_id in &entry.doc.meta.phase1_refs {
            if let Some(&target_idx) = id_to_idx.get(ref_id.as_str()) {
                if target_idx != idx {
                    deps.insert(target_idx);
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
        in_degree[idx] = deps.len();
        for dep in deps {
            dependents[dep].push(idx);
        }
    }

    type TopoHeapKey = (u64, u8, u32, usize, usize);
    let mut heap: BinaryHeap<Reverse<TopoHeapKey>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            let col = docs[idx].doc.collection;
            heap.push(Reverse((
                collection_tier(col),
                collection_sub_rank(col),
                col as u32,
                owner_ranks[idx],
                idx,
            )));
        }
    }

    let mut order = Vec::with_capacity(n);
    while let Some(Reverse((_, _, _, _, idx))) = heap.pop() {
        order.push(idx);
        for &next in &dependents[idx] {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                let col = docs[next].doc.collection;
                heap.push(Reverse((
                    collection_tier(col),
                    collection_sub_rank(col),
                    col as u32,
                    owner_ranks[next],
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::store_migration::deployment::ActorClass;
    use crate::local::store_migration::export::{DocIndexMeta, ExportedDocument, SpillHandle};
    use identity::Did;

    fn make_resolved(
        collection: Collection,
        old_doc_id: &str,
        owner: &Did,
        phase1_refs: Vec<String>,
    ) -> ResolvedDoc {
        ResolvedDoc {
            doc: ExportedDocument {
                collection,
                collection_name: collection.sdl_name().to_owned(),
                old_doc_id: old_doc_id.to_owned(),
                fields_spill: SpillHandle {
                    collection_index: 0,
                    offset: 0,
                    len: 0,
                },
                meta: DocIndexMeta {
                    phase1_refs,
                    ..DocIndexMeta::default()
                },
                owner_did: Some(owner.clone()),
                source_resource: None,
                relationships: Vec::new(),
                export_index: 0,
            },
            owner_did: owner.clone(),
            actor_class: ActorClass::ManagedAgent,
        }
    }

    #[test]
    fn topological_sort_batches_referenced_same_tier_collections_before_dependents() {
        let owner = Did::new("did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK")
            .expect("valid test did");
        let mut docs = Vec::new();
        for i in 0..20 {
            let seg_id = format!("bae-seg-{i:02}");
            let msg_id = format!("bae-msg-{i:02}");
            let content_id = format!("bae-content-{i:02}");
            let change_id = format!("bae-change-{i:02}");
            let comp_id = format!("bae-comp-{i:02}");
            let req_id = format!("bae-req-{i:02}");
            let call_id = format!("bae-call-{i:02}");
            docs.push(make_resolved(
                Collection::AgentMessage,
                &msg_id,
                &owner,
                vec![seg_id.clone(), req_id.clone()],
            ));
            docs.push(make_resolved(
                Collection::AgentOutputSegment,
                &seg_id,
                &owner,
                vec![req_id.clone()],
            ));
            docs.push(make_resolved(
                Collection::ToolFileChange,
                &change_id,
                &owner,
                vec![content_id.clone(), call_id.clone()],
            ));
            docs.push(make_resolved(
                Collection::ToolFileContent,
                &content_id,
                &owner,
                vec![call_id.clone()],
            ));
            docs.push(make_resolved(
                Collection::CompactionEntry,
                &comp_id,
                &owner,
                vec![msg_id, req_id.clone()],
            ));
            docs.push(make_resolved(
                Collection::AgentToolCall,
                &call_id,
                &owner,
                vec![req_id.clone()],
            ));
            docs.push(make_resolved(
                Collection::AgentRequest,
                &req_id,
                &owner,
                Vec::new(),
            ));
        }

        let sorted = topological_sort_docs(docs).expect("topological sort succeeds");
        let last_pos = |col: Collection| {
            sorted
                .iter()
                .rposition(|d| d.doc.collection == col)
                .expect("collection present")
        };
        let first_pos = |col: Collection| {
            sorted
                .iter()
                .position(|d| d.doc.collection == col)
                .expect("collection present")
        };

        assert!(last_pos(Collection::AgentRequest) < first_pos(Collection::AgentToolCall));
        assert!(last_pos(Collection::AgentOutputSegment) < first_pos(Collection::AgentMessage));
        assert!(last_pos(Collection::ToolFileContent) < first_pos(Collection::ToolFileChange));
        assert!(last_pos(Collection::AgentMessage) < first_pos(Collection::CompactionEntry));
    }
}
