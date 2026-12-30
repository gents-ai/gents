use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::message::DocumentSourceKind;
use gents_protocol::output::{MediaData, MessageBlock};
use gents_protocol::request_input::{AttachmentKey, AttachmentReference, RequestAttachment};
use rapidhash::RapidHashMap;
use serde_json::Value;

use super::{Result, StoreMigrationError};

mod streams;
pub use streams::OutputSegmentStreams;
use streams::{expand_slots_for_validation, resolve_compact_ref};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedAttachment {
    pub session_old_id: String,
    pub owner_did: String,
    pub digest: String,
    pub size: usize,
    pub data: String,
}

#[derive(Default)]
pub struct AttachmentExtractor {
    by_session_digest: RapidHashMap<(String, String), ExtractedAttachment>,
    ordered: Vec<ExtractedAttachment>,
}

impl AttachmentExtractor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn rewrite_request_input(
        &mut self,
        session_old_id: &str,
        owner_did: &str,
        input: &mut Value,
    ) -> Result<()> {
        let Some(obj) = input.as_object_mut() else {
            return Ok(());
        };
        let Some(attachments) = obj.get_mut("attachments").and_then(Value::as_array_mut) else {
            return Ok(());
        };
        for item in attachments.iter_mut() {
            if item.get("digest").is_some() && item.get("data").is_none() {
                continue;
            }
            if item.get("data").is_none() {
                continue;
            }
            let inline: RequestAttachment = serde_json::from_value(item.clone()).map_err(|e| {
                StoreMigrationError::AttachmentExtraction {
                    session_id: session_old_id.to_owned(),
                    reason: format!("invalid inline request attachment: {e}"),
                }
            })?;
            let frozen =
                inline
                    .freeze()
                    .map_err(|e| StoreMigrationError::AttachmentExtraction {
                        session_id: session_old_id.to_owned(),
                        reason: format!("validating inline request attachment: {e}"),
                    })?;
            let reference: &AttachmentReference = frozen.reference();
            self.record(
                session_old_id,
                owner_did,
                &reference.digest,
                reference.size,
                frozen.data(),
            )?;
            *item = serde_json::to_value(reference)?;
        }
        Ok(())
    }

    pub fn rewrite_message_blocks(
        &mut self,
        session_old_id: &str,
        owner_did: &str,
        blocks: &mut Value,
        streams: &OutputSegmentStreams,
    ) -> Result<()> {
        if let Some(table_obj) = blocks.as_object_mut() {
            let closing_docs: Vec<String> = table_obj
                .get("closing_documents")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(inner_blocks) = table_obj.get_mut("blocks").and_then(Value::as_array_mut) {
                for block in inner_blocks.iter_mut() {
                    self.rewrite_block_value(
                        session_old_id,
                        owner_did,
                        block,
                        streams,
                        Some(&closing_docs),
                    )?;
                }
                self.validate_blocks_roundtrip(session_old_id, inner_blocks, Some(&closing_docs))?;
            }
            return Ok(());
        }
        if let Some(array) = blocks.as_array_mut() {
            for block in array.iter_mut() {
                self.rewrite_block_value(session_old_id, owner_did, block, streams, None)?;
            }
            self.validate_blocks_roundtrip(session_old_id, array, None)?;
        }
        Ok(())
    }

    fn rewrite_block_value(
        &mut self,
        session_old_id: &str,
        owner_did: &str,
        block: &mut Value,
        streams: &OutputSegmentStreams,
        closing_docs: Option<&[String]>,
    ) -> Result<()> {
        let Some(obj) = block.as_object_mut() else {
            return Ok(());
        };
        if let Some(data_val) = obj.get_mut("data") {
            self.rewrite_media_data_value(
                session_old_id,
                owner_did,
                data_val,
                streams,
                closing_docs,
            )?;
        }
        for value in obj.values_mut() {
            match value {
                Value::Object(_) => {
                    self.rewrite_block_value(
                        session_old_id,
                        owner_did,
                        value,
                        streams,
                        closing_docs,
                    )?;
                }
                Value::Array(items) => {
                    for item in items.iter_mut() {
                        self.rewrite_block_value(
                            session_old_id,
                            owner_did,
                            item,
                            streams,
                            closing_docs,
                        )?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn rewrite_media_data_value(
        &mut self,
        session_old_id: &str,
        owner_did: &str,
        data_val: &mut Value,
        streams: &OutputSegmentStreams,
        closing_docs: Option<&[String]>,
    ) -> Result<()> {
        let Some(obj) = data_val.as_object() else {
            return Ok(());
        };
        if matches!(
            obj.get("type").and_then(Value::as_str),
            Some("base64" | "raw")
        ) && obj.get("data").is_some_and(Value::is_object)
        {
            let media: MediaData = serde_json::from_value(data_val.clone()).map_err(|e| {
                StoreMigrationError::AttachmentExtraction {
                    session_id: session_old_id.to_owned(),
                    reason: format!("invalid persisted MediaData block: {e}"),
                }
            })?;
            let payload_ref = match media {
                MediaData::Base64 { data } | MediaData::Raw { data } => data,
                _ => return Ok(()),
            };
            let resolved_ref = resolve_compact_ref(&payload_ref, closing_docs)?;
            let encoded = streams.resolve_stream(&resolved_ref).ok_or_else(|| {
                StoreMigrationError::AttachmentExtraction {
                    session_id: session_old_id.to_owned(),
                    reason: format!(
                        "missing AgentOutputSegment bytes for close_doc_id {}",
                        resolved_ref.close_doc_id
                    ),
                }
            })?;
            let url = self.extract_base64(session_old_id, owner_did, &encoded)?;
            *data_val = serde_json::to_value(MediaData::Url { url })?;
            return Ok(());
        }
        if matches!(
            obj.get("type").and_then(Value::as_str),
            Some("base64" | "raw")
        ) && obj.contains_key("value")
        {
            let kind: DocumentSourceKind =
                serde_json::from_value(data_val.clone()).map_err(|e| {
                    StoreMigrationError::AttachmentExtraction {
                        session_id: session_old_id.to_owned(),
                        reason: format!("invalid DocumentSourceKind block: {e}"),
                    }
                })?;
            let url = match kind {
                DocumentSourceKind::Base64(b64) => {
                    self.extract_base64(session_old_id, owner_did, &b64)?
                }
                DocumentSourceKind::Raw(bytes) => {
                    self.extract_raw(session_old_id, owner_did, &bytes)?
                }
                _ => return Ok(()),
            };
            *data_val = serde_json::to_value(DocumentSourceKind::Url(url))?;
        }
        Ok(())
    }

    fn extract_base64(
        &mut self,
        session_old_id: &str,
        owner_did: &str,
        encoded: &str,
    ) -> Result<String> {
        let raw =
            STANDARD
                .decode(encoded)
                .map_err(|e| StoreMigrationError::AttachmentExtraction {
                    session_id: session_old_id.to_owned(),
                    reason: format!("decoding inline message attachment base64: {e}"),
                })?;
        self.extract_raw(session_old_id, owner_did, &raw)
    }

    fn extract_raw(&mut self, session_old_id: &str, owner_did: &str, raw: &[u8]) -> Result<String> {
        let canonical = STANDARD.encode(raw);
        let key = AttachmentKey::of(raw);
        self.record(session_old_id, owner_did, &key.digest, key.size, &canonical)?;
        Ok(key.url())
    }

    fn validate_blocks_roundtrip(
        &self,
        session_old_id: &str,
        blocks: &[Value],
        closing_docs: Option<&[String]>,
    ) -> Result<()> {
        for block in blocks {
            let Some(obj) = block.as_object() else {
                continue;
            };
            let ty = obj.get("type").and_then(Value::as_str);
            if ty == Some("media") && obj.get("kind").is_some() {
                let mut check = block.clone();
                if let Some(docs) = closing_docs {
                    expand_slots_for_validation(&mut check, docs);
                }
                let _: MessageBlock = serde_json::from_value(check).map_err(|e| {
                    StoreMigrationError::AttachmentExtraction {
                        session_id: session_old_id.to_owned(),
                        reason: format!("rewritten MessageBlock failed protocol decode: {e}"),
                    }
                })?;
            } else if let Some(data_val) = obj.get("data") {
                if data_val.get("value").is_some() {
                    let _: DocumentSourceKind =
                        serde_json::from_value(data_val.clone()).map_err(|e| {
                            StoreMigrationError::AttachmentExtraction {
                                session_id: session_old_id.to_owned(),
                                reason: format!(
                                    "rewritten DocumentSourceKind failed protocol decode: {e}"
                                ),
                            }
                        })?;
                }
            }
        }
        Ok(())
    }

    fn record(
        &mut self,
        session_old_id: &str,
        owner_did: &str,
        digest: &str,
        size: usize,
        data: &str,
    ) -> Result<()> {
        let key = (session_old_id.to_owned(), digest.to_owned());
        if let Some(existing) = self.by_session_digest.get(&key) {
            if existing.size != size || existing.data != data {
                return Err(StoreMigrationError::ConflictingAttachmentPayload {
                    session_id: session_old_id.to_owned(),
                    digest: digest.to_owned(),
                });
            }
            return Ok(());
        }
        let extracted = ExtractedAttachment {
            session_old_id: session_old_id.to_owned(),
            owner_did: owner_did.to_owned(),
            digest: digest.to_owned(),
            size,
            data: data.to_owned(),
        };
        self.by_session_digest.insert(key, extracted.clone());
        self.ordered.push(extracted);
        Ok(())
    }

    pub fn into_attachments(self) -> Vec<ExtractedAttachment> {
        self.ordered
    }
}
