use std::collections::BTreeMap;

use rapidhash::{HashMapExt, RapidHashMap};
use schema::{CollectionVersion, FieldKind, ScalarKind};
use serde_json::{Map, Value};

use super::cid_rewrite::{
    rewrite_manifest_blocks_json, rewrite_source_boundary_json, rewrite_tool_file_changes,
    rewrite_transcript_fact_refs,
};
use super::payload_rewrite::{
    remap_json_any_keys, remap_json_typed_keys, remap_polymorphic_source_id,
    rewrite_agent_message_blocks, rewrite_agent_message_key, rewrite_json_string_doc_ids,
    rewrite_output_segment_source_key,
};
use super::remap::RemapTable;
use crate::local::store_migration::catalog::{
    edges_for_collection, resolve_field_reference, Collection, FieldReferenceResolution,
    ReplayPhase,
};
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) const CONTROL_JSON_DOC_ID_KEYS: &[&str] = &[
    "session_doc_id",
    "agent_doc_id",
    "request_doc_id",
    "tool_call_doc_id",
    "command_doc_id",
    "question_doc_id",
    "reply_request_doc_id",
    "goal_doc_id",
    "target_request_doc_id",
    "slot_request_doc_id",
    "replaces_request_doc_id",
    "root_request_doc_id",
    "assignment_root_request_doc_id",
    "published_request_doc_id",
    "initial_request_doc_id",
    "resumed_request_doc_id",
    "message_doc_id",
    "parent_request_doc_id",
    "opening_request_doc_id",
    "chain_root_doc_id",
    "resume_of",
    "replayed_from",
];

pub(super) struct Phase1Prepared {
    pub(super) create_input: Map<String, Value>,
    pub(super) deferred_fields: Map<String, Value>,
    pub(super) deferred_json: Map<String, Value>,
    pub(super) deferred_json_strings: BTreeMap<String, String>,
}

pub(super) fn prepare_phase1_input(
    col: Collection,
    fields: &Map<String, Value>,
    cv: &CollectionVersion,
    remap: &RemapTable,
    policy_id_remap: &RapidHashMap<String, String>,
) -> Result<Phase1Prepared> {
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

    let mut phase1_fks: RapidHashMap<&str, Collection> = RapidHashMap::new();
    let mut phase2_fks: RapidHashMap<&str, Collection> = RapidHashMap::new();
    for edge in edges_for_collection(col) {
        match edge.phase {
            ReplayPhase::Phase1Immutable => {
                phase1_fks.insert(edge.field, edge.target);
            }
            ReplayPhase::Phase2Mutable => {
                phase2_fks.insert(edge.field, edge.target);
            }
        }
    }

    let mut create_input = Map::new();
    let mut deferred_fields = Map::new();
    let mut deferred_json = Map::new();
    let mut deferred_json_strings = BTreeMap::new();
    let col_name = col.sdl_name();
    let old_request_doc_id = fields.get("request_doc_id").and_then(Value::as_str);

    for (name, raw_val) in fields {
        let Some(kind) = field_kinds.get(name.as_str()) else {
            continue;
        };
        if raw_val.is_null() {
            continue;
        }
        if phase2_fks.contains_key(name.as_str())
            || (col == Collection::Trigger && name == "last_fired_source_doc_id")
        {
            deferred_fields.insert(name.clone(), raw_val.clone());
            continue;
        }
        if is_deferred_json_field(col, name) {
            deferred_json.insert(name.clone(), raw_val.clone());
            continue;
        }
        if is_deferred_json_string_field(col, name) {
            if let Some(raw) = raw_val.as_str() {
                deferred_json_strings.insert(name.clone(), raw.to_owned());
            }
            continue;
        }

        let mut val = raw_val.clone();
        if matches!(kind, FieldKind::ScalarArray(_)) && val.as_array().is_some_and(Vec::is_empty) {
            continue;
        }
        if let Some(&target_col) = phase1_fks.get(name.as_str()) {
            if let Some(old_id) = val.as_str().filter(|s| !s.is_empty()) {
                let mapped = remap.docs.get(old_id);
                match resolve_field_reference(col, name, old_id, mapped.map(|e| e.collection)) {
                    FieldReferenceResolution::Remap => {
                        if let Some(entry) = mapped {
                            val = Value::String(entry.new_doc_id.clone());
                        }
                    }
                    FieldReferenceResolution::PreserveVerbatim => {}
                    FieldReferenceResolution::RefuseUnresolved
                    | FieldReferenceResolution::RefuseWrongCollection => {
                        return Err(StoreMigrationError::UnresolvedReference {
                            collection: col_name.to_owned(),
                            field: name.clone(),
                            old_id: old_id.to_owned(),
                            expected_target: target_col.sdl_name().to_owned(),
                        });
                    }
                }
            }
        }
        rewrite_phase1_field(col, name, &mut val, fields, remap, policy_id_remap)?;
        create_input.insert(name.clone(), val);
    }

    if col == Collection::AgentMessage {
        rewrite_agent_message_key(&mut create_input, old_request_doc_id, remap)?;
    }
    if col == Collection::AgentOutputSegment {
        rewrite_output_segment_source_key(&mut create_input);
    }

    Ok(Phase1Prepared {
        create_input,
        deferred_fields,
        deferred_json,
        deferred_json_strings,
    })
}

fn is_deferred_json_field(col: Collection, name: &str) -> bool {
    matches!(
        (col, name),
        (Collection::AgentRequest, "terminal_output")
            | (Collection::AgentSession, "provenance" | "observation")
            | (Collection::AgentToolCall, "terminal_output" | "job_pin")
    )
}

fn is_deferred_json_string_field(col: Collection, name: &str) -> bool {
    matches!(
        (col, name),
        (Collection::AgentSessionInputEdit, "receipt_json")
            | (Collection::GoalObservation, "observation_json")
            | (Collection::AgentToolControl, "outcome_json")
    )
}

fn rewrite_phase1_field(
    col: Collection,
    name: &str,
    val: &mut Value,
    all_fields: &Map<String, Value>,
    remap: &RemapTable,
    policy_id_remap: &RapidHashMap<String, String>,
) -> Result<()> {
    let col_name = col.sdl_name();
    match (col, name) {
        (Collection::AgentRequest, "input") => {
            remap_json_typed_keys(
                val,
                &[
                    ("root_request_doc_id", Collection::AgentRequest),
                    ("slot_request_doc_id", Collection::AgentRequest),
                    ("replaces_request_doc_id", Collection::AgentRequest),
                ],
                remap,
                col_name,
                name,
            )?;
            if let Some(reply) = val.get_mut("question_reply") {
                remap_json_typed_keys(
                    reply,
                    &[("source_doc_id", Collection::Question)],
                    remap,
                    col_name,
                    "input.question_reply",
                )?;
            }
        }
        (Collection::AgentRequest, "caused_by_source_doc_id") => {
            if let Some(old_id) = val.as_str() {
                let new_id = remap_polymorphic_source_id(old_id, None, remap, col_name, name)?;
                *val = Value::String(new_id);
            }
        }
        (Collection::TriggerFire | Collection::FireOutcome, "source_doc_id") => {
            if let Some(old_id) = val.as_str() {
                let src_col = all_fields.get("source_collection").and_then(Value::as_str);
                let new_id = remap_polymorphic_source_id(old_id, src_col, remap, col_name, name)?;
                *val = Value::String(new_id);
            }
        }
        (Collection::CallbackInvocation, "origin") => {
            remap_json_any_keys(val, &["source_doc_id"], remap);
        }
        (Collection::OwedDelivery, "subject_doc_id") => {
            if let Some(old_id) = val.as_str() {
                let kind = all_fields.get("subject_kind").and_then(Value::as_str);
                let new_id = remap_polymorphic_source_id(old_id, kind, remap, col_name, name)?;
                *val = Value::String(new_id);
            }
        }
        (Collection::AgentMessage, "publication") => {
            remap_json_typed_keys(
                val,
                &[
                    ("tool_call_doc_id", Collection::AgentToolCall),
                    ("close_doc_id", Collection::AgentOutputSegment),
                    ("origin_message_doc_id", Collection::AgentMessage),
                ],
                remap,
                col_name,
                name,
            )?;
        }
        (Collection::AgentMessage, "blocks") => {
            rewrite_agent_message_blocks(val, remap)?;
        }
        (Collection::AgentOutputSegment, "source" | "writer") => {
            remap_json_typed_keys(
                val,
                &[("tool_call_doc_id", Collection::AgentToolCall)],
                remap,
                col_name,
                name,
            )?;
        }
        (Collection::ToolFileChange, "file_changes") => {
            rewrite_tool_file_changes(val, remap)?;
        }
        (Collection::CompactionEntry | Collection::PruneEntry, "source_message_versions") => {
            rewrite_transcript_fact_refs(val, remap, col_name)?;
        }
        (Collection::RenderedRequest, "request_json") => {
            if let Some(raw) = val.as_str() {
                *val = Value::String(rewrite_manifest_blocks_json(raw, remap, col_name, name)?);
            }
        }
        (
            Collection::RenderedRequest | Collection::ProviderContextReduction,
            "request_commit_cid",
        ) => {
            if let Some(old_req) = all_fields
                .get("request_doc_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if let Ok(cid) =
                    remap.lookup_composite_cid(old_req, Collection::AgentRequest, col_name, name)
                {
                    *val = Value::String(cid.to_owned());
                }
            }
        }
        (Collection::ProviderContextReduction, "source_boundary_json") => {
            if let Some(raw) = val.as_str() {
                *val = Value::String(rewrite_source_boundary_json(raw, remap)?);
            }
        }
        (
            Collection::ProviderContextReduction,
            "compacted_prefix_json" | "retained_suffix_json" | "checkpoint_messages_json",
        ) => {
            if let Some(raw) = val.as_str() {
                *val = Value::String(rewrite_manifest_blocks_json(raw, remap, col_name, name)?);
            }
        }
        (
            Collection::AgentSessionInputEdit
            | Collection::AgentSessionGoalControl
            | Collection::AgentToolControl,
            "intent_json",
        )
        | (Collection::AgentSessionGoalReceipt, "receipt_json") => {
            if let Some(raw) = val.as_str() {
                *val = Value::String(rewrite_json_string_doc_ids(
                    raw,
                    CONTROL_JSON_DOC_ID_KEYS,
                    remap,
                )?);
            }
        }
        (
            Collection::ProjectionAcpBinding,
            "policy_id" | "staged_policy_id" | "previous_policy_id",
        )
        | (Collection::CertifiedAssignmentState, "policy_id") => {
            if let Some(old_id) = val.as_str().filter(|s| !s.is_empty()) {
                if let Some(new_id) = policy_id_remap.get(old_id) {
                    *val = Value::String(new_id.clone());
                }
            }
        }
        (Collection::NetworkEnrollmentGrant, "tuples" | "requested") => {
            let requires_live_target = all_fields.get("withdrawn_at").is_none_or(Value::is_null)
                || all_fields
                    .get("withdrawal_owed_at")
                    .is_some_and(|v| !v.is_null())
                || all_fields
                    .get("restoration_owed_at")
                    .is_some_and(|v| !v.is_null());
            if let Some(items) = val.as_array_mut() {
                for item in items {
                    if let Some(old_agent) = item
                        .as_str()
                        .and_then(|s| s.strip_prefix("agent-invoker:"))
                        .filter(|s| !s.is_empty())
                    {
                        match remap.lookup_typed(old_agent, Collection::Agent, col_name, name) {
                            Ok(new_agent) => {
                                *item = Value::String(format!("agent-invoker:{new_agent}"));
                            }
                            Err(err) if requires_live_target => return Err(err),
                            Err(_) => {}
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}
