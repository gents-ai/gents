//! The stored files one request's messages name: their bytes for the provider,
//! and their references for the record of its calls.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use gents_protocol::error_chain::PassedThrough;
use gents_protocol::message::{DocumentSourceKind, Message, UserContent};
use gents_protocol::request_input::{AttachmentKey, AttachmentReference};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum AttachmentReadError {
    #[error(
        "The conversation names an attached file, but this model call cannot read stored files"
    )]
    NoSource,
    #[error(transparent)]
    Read(#[from] PassedThrough),
}

/// Reads a stored file, which its message calls `name`, as the base64 of its
/// bytes.
pub trait AttachmentSource: Send + Sync {
    fn read<'a>(
        &'a self,
        key: &'a AttachmentKey,
        name: &'a str,
    ) -> BoxFuture<'a, Result<String, AttachmentReadError>>;
}

/// The files one request has read. Its model calls run one after another, so
/// each file is read once.
pub struct RequestFiles {
    source: Arc<dyn AttachmentSource>,
    files: Mutex<Vec<(AttachmentKey, String)>>,
}

impl RequestFiles {
    pub fn new(source: Arc<dyn AttachmentSource>) -> Self {
        Self {
            source,
            files: Mutex::default(),
        }
    }

    /// Replaces each reference in `messages` with the file it names.
    pub async fn restore(&self, messages: &mut [Message]) -> Result<(), AttachmentReadError> {
        for message in messages {
            for (key, name, source) in references(message) {
                *source = DocumentSourceKind::Base64(self.data(key, name).await?);
            }
        }
        Ok(())
    }

    /// Replaces each file this request has read with its reference, in the
    /// image and document blocks of the body's user messages.
    pub fn name_known(&self, body: &mut Value) {
        let files = self.files();
        if files.is_empty() {
            return;
        }
        for conversation in ["messages", "input"] {
            for message in items(body.get_mut(conversation)) {
                if message["role"] != "user" {
                    continue;
                }
                for block in items(message.get_mut("content")) {
                    if matches!(
                        block["type"].as_str(),
                        Some(
                            "image"
                                | "document"
                                | "image_url"
                                | "input_image"
                                | "file"
                                | "input_file"
                        )
                    ) {
                        name_in(block, &files);
                    }
                }
            }
        }
    }

    async fn data(&self, key: AttachmentKey, name: &str) -> Result<String, AttachmentReadError> {
        let known = self
            .files()
            .iter()
            .find(|(known, _)| *known == key)
            .map(|(_, data)| data.clone());
        if let Some(data) = known {
            return Ok(data);
        }
        let data = self.source.read(&key, name).await?;
        self.files().push((key, data.clone()));
        Ok(data)
    }

    fn files(&self) -> MutexGuard<'_, Vec<(AttachmentKey, String)>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Restores `messages` from `files`, or refuses them when they name a file and
/// the call has none.
pub(crate) async fn restore(
    files: Option<&RequestFiles>,
    messages: &mut [Message],
) -> Result<(), AttachmentReadError> {
    match files {
        Some(files) => files.restore(messages).await,
        None if messages.iter().any(names_a_file) => Err(AttachmentReadError::NoSource),
        None => Ok(()),
    }
}

pub(crate) fn names_a_file(message: &Message) -> bool {
    !AttachmentReference::from_message(message).is_empty()
}

/// Each stored file `message` names, what it calls the file and the place the
/// bytes belong.
pub(crate) fn references(
    message: &mut Message,
) -> impl Iterator<Item = (AttachmentKey, &str, &mut DocumentSourceKind)> {
    let parts = match message {
        Message::User { content } => content.as_mut_slice(),
        _ => &mut [],
    };
    parts.iter_mut().filter_map(|part| {
        let (source, params) = match part {
            UserContent::Image(image) => (&mut image.data, &image.additional_params),
            UserContent::Document(document) => (&mut document.data, &document.additional_params),
            _ => return None,
        };
        let name = params.as_ref()?.get("gents_attachment")?.as_str()?;
        let key = match &*source {
            DocumentSourceKind::Url(url) => AttachmentKey::from_url(url)?,
            _ => return None,
        };
        Some((key, name, source))
    })
}

fn items(value: Option<&mut Value>) -> impl Iterator<Item = &mut Value> {
    value.and_then(Value::as_array_mut).into_iter().flatten()
}

fn name_in(value: &mut Value, files: &[(AttachmentKey, String)]) {
    match value {
        Value::String(text) => {
            const BASE64: &str = ";base64,";
            let start = text
                .starts_with("data:")
                .then(|| text.find(BASE64))
                .flatten()
                .map_or(0, |at| at + BASE64.len());
            let named = files
                .iter()
                .find(|(_, data)| text[start..] == **data)
                .map(|(key, _)| format!("{}{}", &text[..start], key.url()));
            if let Some(named) = named {
                *text = named;
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|value| name_in(value, files)),
        Value::Object(fields) => fields.values_mut().for_each(|value| name_in(value, files)),
        _ => {}
    }
}

#[cfg(test)]
mod tests;
