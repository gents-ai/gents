use gents_protocol::output::reconstruction::{reconstruct_stream, ObservedSegment};
use gents_protocol::output::{OutputSegment, PayloadRef};
use serde_json::{Map, Value};

use crate::local::store_migration::{Result, StoreMigrationError};

const SEGMENT_FIELDS: &[&str] = &[
    "node_did",
    "requester_did",
    "session_id",
    "request_doc_id",
    "source",
    "ordinal",
    "writer",
    "runs",
    "stream_bytes_after",
    "payload",
    "close",
    "created_at",
];

/// Decoded `AgentOutputSegment` records so persisted RC8
/// `MediaData::{Base64,Raw} { data: PayloadRef }` blocks reconstruct through
/// `gents_protocol::output::reconstruction::reconstruct_stream`.
#[derive(Default)]
pub struct OutputSegmentStreams {
    segments: Vec<(String, OutputSegment)>,
}

impl OutputSegmentStreams {
    pub fn from_segments<'a, I>(segments: I) -> Self
    where
        I: IntoIterator<Item = (&'a str, &'a Map<String, Value>)>,
    {
        let mut parsed = Vec::new();
        for (doc_id, fields) in segments {
            let mut projected = Map::new();
            for &key in SEGMENT_FIELDS {
                if let Some(val) = fields.get(key) {
                    if !val.is_null() {
                        projected.insert(key.to_owned(), val.clone());
                    }
                }
            }
            if let Ok(segment) = serde_json::from_value::<OutputSegment>(Value::Object(projected)) {
                parsed.push((doc_id.to_owned(), segment));
            }
        }
        Self { segments: parsed }
    }

    pub fn resolve_stream(&self, reference: &PayloadRef) -> Option<String> {
        let observed: Vec<ObservedSegment<'_>> = self
            .segments
            .iter()
            .map(|(doc_id, segment)| ObservedSegment {
                doc_id: doc_id.as_str(),
                segment,
            })
            .collect();
        reconstruct_stream(&observed, &[], &[], reference)
            .ok()
            .map(|stream| stream.text)
    }
}

pub(super) fn resolve_compact_ref(
    reference: &PayloadRef,
    closing_docs: Option<&[String]>,
) -> Result<PayloadRef> {
    let Some(docs) = closing_docs else {
        return Ok(reference.clone());
    };
    let slot = reference.close_doc_id.parse::<usize>().map_err(|_| {
        StoreMigrationError::AttachmentExtraction {
            session_id: String::new(),
            reason: format!("invalid compact reference slot {}", reference.close_doc_id),
        }
    })?;
    let resolved = docs
        .get(slot)
        .ok_or_else(|| StoreMigrationError::AttachmentExtraction {
            session_id: String::new(),
            reason: format!("missing compact reference slot {slot}"),
        })?;
    Ok(PayloadRef {
        close_doc_id: resolved.clone(),
        ..reference.clone()
    })
}

pub(super) fn expand_slots_for_validation(value: &mut Value, docs: &[String]) {
    match value {
        Value::Object(map) => {
            if let Some(slot_str) = map.get("close_doc_id").and_then(Value::as_str) {
                if let Ok(slot) = slot_str.parse::<usize>() {
                    if let Some(doc_id) = docs.get(slot) {
                        map.insert("close_doc_id".to_owned(), Value::String(doc_id.clone()));
                    }
                }
            }
            for child in map.values_mut() {
                expand_slots_for_validation(child, docs);
            }
        }
        Value::Array(items) => {
            for item in items {
                expand_slots_for_validation(item, docs);
            }
        }
        _ => {}
    }
}
