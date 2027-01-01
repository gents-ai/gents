use serde_json::{Map, Value};

use crate::local::store_migration::catalog::{edges_for_collection, Collection, ReplayPhase};

const INDEX_STRING_KEYS: &[&str] = &[
    "_nodeID",
    "_owning_tenantID",
    "_workspaceID",
    "_agentID",
    "_filed_underID",
    "_requestID",
    "_controlID",
    "_questionID",
    "node_did",
    "owner_did",
    "owner_node_did",
    "agent_did",
    "agent_doc_id",
    "creation_nonce",
    "tenant_id",
    "workspace_id",
    "session_id",
    "session_doc_id",
    "request_doc_id",
    "command_doc_id",
    "question_doc_id",
    "reply_request_doc_id",
    "trigger_id",
    "callback_id",
];

#[derive(Debug, Clone, Default)]
pub struct DocIndexMeta {
    pub strings: Vec<(&'static str, String)>,
    pub phase1_refs: Vec<String>,
    pub consumer_agent_doc_id: Option<String>,
    pub consumer_agent_did: Option<String>,
    pub consumer_trigger_id: Option<String>,
    pub consumer_callback_id: Option<String>,
    pub attachment_digest: Option<String>,
    pub synthesized_parents: Vec<(&'static str, String)>,
    pub remove_filed_under: bool,
}

impl DocIndexMeta {
    pub fn from_fields(collection: Collection, fields: &Map<String, Value>) -> Self {
        let mut strings = Vec::new();
        for &key in INDEX_STRING_KEYS {
            if let Some(val) = fields
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                strings.push((key, val.to_owned()));
            }
        }
        let mut phase1_refs = Vec::new();
        for edge in edges_for_collection(collection) {
            if edge.phase != ReplayPhase::Phase1Immutable {
                continue;
            }
            if let Some(ref_id) = fields
                .get(edge.field)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                phase1_refs.push(ref_id.to_owned());
            }
        }
        collect_embedded_phase1_refs(collection, fields, &mut phase1_refs);

        let mut meta = Self {
            strings,
            phase1_refs,
            ..Self::default()
        };
        if collection == Collection::EventGroupState {
            if let Some(consumer) = fields.get("consumer").and_then(Value::as_object) {
                meta.consumer_agent_doc_id = non_empty_owned(consumer, "agent_doc_id");
                meta.consumer_agent_did = non_empty_owned(consumer, "agent_did");
                meta.consumer_trigger_id = non_empty_owned(consumer, "trigger_id");
                meta.consumer_callback_id = non_empty_owned(consumer, "callback_id");
            }
        }
        if collection == Collection::Attachment {
            meta.attachment_digest = non_empty_owned(fields, "digest");
        }
        meta
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        if let Some((_, val)) = self.synthesized_parents.iter().find(|(k, _)| *k == key) {
            return Some(val.as_str());
        }
        if self.remove_filed_under && key == "_filed_underID" {
            return None;
        }
        self.strings
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn apply_to_fields(&self, fields: &mut Map<String, Value>) {
        if self.remove_filed_under {
            fields.remove("_filed_underID");
        }
        for (k, v) in &self.synthesized_parents {
            fields.insert((*k).to_owned(), Value::String(v.clone()));
        }
    }
}

fn non_empty_owned(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn non_empty_str<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn collect_json_str_keys(value: &Value, keys: &[&str], out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if keys.contains(&k.as_str()) {
                    if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                        out.push(s.to_owned());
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

fn collect_embedded_phase1_refs(
    collection: Collection,
    fields: &Map<String, Value>,
    refs: &mut Vec<String>,
) {
    match collection {
        Collection::AgentRequest => {
            if let Some(src) = non_empty_str(fields, "caused_by_source_doc_id") {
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
                    refs,
                );
                if let Some(reply) = input.get("question_reply") {
                    collect_json_str_keys(reply, &["source_doc_id"], refs);
                }
            }
        }
        Collection::TriggerFire | Collection::FireOutcome => {
            if let Some(src) = non_empty_str(fields, "source_doc_id") {
                refs.push(src.to_owned());
            }
        }
        Collection::CallbackInvocation => {
            if let Some(origin) = fields.get("origin") {
                collect_json_str_keys(origin, &["source_doc_id"], refs);
            }
        }
        Collection::OwedDelivery => {
            if let Some(subj) = non_empty_str(fields, "subject_doc_id") {
                refs.push(subj.to_owned());
            }
        }
        Collection::AgentMessage => {
            if let Some(pub_val) = fields.get("publication") {
                collect_json_str_keys(
                    pub_val,
                    &["tool_call_doc_id", "close_doc_id", "origin_message_doc_id"],
                    refs,
                );
            }
            if let Some(blocks) = fields.get("blocks") {
                if let Some(closing) = blocks.get("closing_documents").and_then(Value::as_array) {
                    for id in closing.iter().filter_map(Value::as_str) {
                        refs.push(id.to_owned());
                    }
                }
                collect_json_str_keys(blocks, &["tool_call_doc_id", "close_doc_id"], refs);
            }
        }
        Collection::AgentOutputSegment => {
            for key in ["source", "writer"] {
                if let Some(val) = fields.get(key) {
                    collect_json_str_keys(val, &["tool_call_doc_id"], refs);
                }
            }
        }
        Collection::ToolFileChange => {
            if let Some(changes) = fields.get("file_changes") {
                collect_json_str_keys(changes, &["tool_call_doc_id", "content_doc_id"], refs);
            }
        }
        Collection::CompactionEntry | Collection::PruneEntry => {
            if let Some(versions) = fields.get("source_message_versions") {
                collect_json_str_keys(versions, &["doc_id"], refs);
            }
        }
        Collection::RenderedRequest => {
            if let Some(raw) = fields.get("request_json").and_then(Value::as_str) {
                if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                    collect_json_str_keys(&parsed, &["doc_id"], refs);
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
                        collect_json_str_keys(&parsed, &["doc_id", "request_doc_id"], refs);
                    }
                }
            }
        }
        Collection::NetworkEnrollmentGrant => {
            for key in ["tuples", "requested"] {
                if let Some(items) = fields.get(key).and_then(Value::as_array) {
                    for entry in items.iter().filter_map(Value::as_str) {
                        if let Some(agent_id) = entry
                            .strip_prefix("agent-invoker:")
                            .filter(|s| !s.is_empty())
                        {
                            refs.push(agent_id.to_owned());
                        }
                    }
                }
            }
        }
        _ => {}
    }
}
