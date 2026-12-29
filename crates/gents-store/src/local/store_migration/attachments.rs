use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::request_input::{AttachmentKey, AttachmentReference, RequestAttachment};
use rapidhash::RapidHashMap;
use serde_json::{Map, Value};

use super::{Result, StoreMigrationError};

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
    ) -> Result<()> {
        let Some(array) = blocks.as_array_mut() else {
            return Ok(());
        };
        for block in array.iter_mut() {
            let Some(obj) = block.as_object_mut() else {
                continue;
            };
            self.rewrite_block_object(session_old_id, owner_did, obj)?;
        }
        Ok(())
    }

    fn rewrite_block_object(
        &mut self,
        session_old_id: &str,
        owner_did: &str,
        obj: &mut Map<String, Value>,
    ) -> Result<()> {
        if let Some(data_val) = obj.get_mut("data") {
            if let Some(base64_str) = extract_inline_base64(data_val) {
                let raw = STANDARD.decode(&base64_str).map_err(|e| {
                    StoreMigrationError::AttachmentExtraction {
                        session_id: session_old_id.to_owned(),
                        reason: format!("decoding inline message attachment base64: {e}"),
                    }
                })?;
                let canonical = STANDARD.encode(&raw);
                let key = AttachmentKey::of(&raw);
                self.record(session_old_id, owner_did, &key.digest, key.size, &canonical)?;
                replace_with_attachment_url(data_val, &key.url());
            }
        }
        for value in obj.values_mut() {
            match value {
                Value::Object(nested) => {
                    self.rewrite_block_object(session_old_id, owner_did, nested)?;
                }
                Value::Array(items) => {
                    for item in items {
                        if let Some(nested) = item.as_object_mut() {
                            self.rewrite_block_object(session_old_id, owner_did, nested)?;
                        }
                    }
                }
                _ => {}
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

fn extract_inline_base64(data_val: &Value) -> Option<String> {
    let obj = data_val.as_object()?;
    if obj.get("type").and_then(Value::as_str) == Some("base64") {
        return obj.get("data").and_then(Value::as_str).map(str::to_owned);
    }
    if let Some(encoded) = obj.get("Base64").and_then(Value::as_str) {
        return Some(encoded.to_owned());
    }
    None
}

fn replace_with_attachment_url(data_val: &mut Value, url: &str) {
    let Some(obj) = data_val.as_object_mut() else {
        return;
    };
    if obj.get("type").and_then(Value::as_str) == Some("base64") {
        obj.insert("type".to_owned(), Value::String("url".to_owned()));
        obj.insert("data".to_owned(), Value::String(url.to_owned()));
    } else if obj.contains_key("Base64") {
        obj.remove("Base64");
        obj.insert("Url".to_owned(), Value::String(url.to_owned()));
    }
}
