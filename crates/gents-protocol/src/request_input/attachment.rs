use crate::message::{
    Document, DocumentMediaType, DocumentSourceKind, Image, ImageDetail, ImageMediaType, Message,
    UserContent,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};

pub const MAX_ATTACHMENT_ENCODED_BYTES: usize = 5_592_408;
pub const MAX_TOTAL_ATTACHMENT_ENCODED_BYTES: usize = 11_184_816;
pub const MAX_ATTACHMENTS: usize = 4;
const KEY_SCHEME: &str = "gents-attachment:";

#[derive(Debug, thiserror::Error)]
pub enum AttachmentError {
    #[error("The attachment needs a file name")]
    MissingName,
    #[error("The attachment file name exceeds 1024 UTF-8 bytes")]
    NameTooLong,
    #[error("The file is empty")]
    Empty,
    #[error("Attachment exceeds 4 MiB")]
    TooLarge,
    #[error("Unsupported file. Choose PNG, JPEG, GIF, WebP, PDF or UTF-8 text")]
    Unsupported,
    #[error("Invalid attachment encoding")]
    InvalidEncoding,
    #[error("Attachment encoding must be canonical base64")]
    NonCanonicalEncoding,
    #[error("Text attachments must be UTF-8")]
    TextNotUtf8,
    #[error("The attachment's digest must be 64 lowercase hex digits")]
    InvalidDigest,
    #[error("Attach up to 4 files, at most 4 MiB each and 8 MiB total")]
    LimitsExceeded,
}

/// A file with its bytes, as a person attached it. The name is display
/// metadata, never a path to reopen on the executing node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestAttachment {
    pub name: String,
    pub media_type: String,
    pub data: String,
}

/// What names a stored file inside its session: the BLAKE3 hash of the raw
/// bytes and their count.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AttachmentKey {
    pub digest: String,
    pub size: usize,
}

impl AttachmentKey {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            digest: blake3::hash(bytes).to_hex().to_string(),
            size: bytes.len(),
        }
    }

    pub fn url(&self) -> String {
        format!("{KEY_SCHEME}{}:{}", self.digest, self.size)
    }

    pub fn from_url(url: &str) -> Option<Self> {
        let (digest, size) = url.strip_prefix(KEY_SCHEME)?.split_once(':')?;
        let key = Self {
            digest: digest.into(),
            size: size.parse().ok()?,
        };
        (is_digest(digest)
            && key.url() == url
            && key.size != 0
            && key.encoded_len() <= MAX_ATTACHMENT_ENCODED_BYTES)
            .then_some(key)
    }

    /// The length of the file's base64.
    pub fn encoded_len(&self) -> usize {
        self.size.div_ceil(3).saturating_mul(4)
    }
}

fn is_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// A file as the signed request and the prompt name it. The session holds its
/// bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentReference {
    pub name: String,
    pub media_type: String,
    pub digest: String,
    pub size: usize,
}

impl AttachmentReference {
    pub fn key(&self) -> AttachmentKey {
        AttachmentKey {
            digest: self.digest.clone(),
            size: self.size,
        }
    }

    pub fn validate(&self) -> Result<(), AttachmentError> {
        check_limits(&self.name, &self.media_type, self.key().encoded_len())?;
        if !is_digest(&self.digest) {
            return Err(AttachmentError::InvalidDigest);
        }
        Ok(())
    }

    pub fn to_content(&self) -> UserContent {
        content(
            &self.name,
            &self.media_type,
            DocumentSourceKind::Url(self.key().url()),
        )
    }

    pub fn from_message(message: &Message) -> Vec<Self> {
        named_parts(message)
            .filter_map(|(name, media_type, data)| {
                let DocumentSourceKind::Url(url) = data else {
                    return None;
                };
                let key = AttachmentKey::from_url(url)?;
                Some(Self {
                    name: name.into(),
                    media_type: media_type.into(),
                    digest: key.digest,
                    size: key.size,
                })
            })
            .collect()
    }

    pub fn open(self, data: String) -> RequestAttachment {
        RequestAttachment {
            name: self.name,
            media_type: self.media_type,
            data,
        }
    }
}

/// A checked file on its way to storage. Only [`RequestAttachment::freeze`]
/// makes one, so its reference always names its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentFile {
    reference: AttachmentReference,
    data: String,
}

impl AttachmentFile {
    pub fn reference(&self) -> &AttachmentReference {
        &self.reference
    }

    /// The file's canonical base64.
    pub fn data(&self) -> &str {
        &self.data
    }
}

/// How many bytes longer `body` was before its files were replaced by their
/// keys. Negative when the files are shorter than the keys that name them.
pub fn omitted_attachment_bytes(body: &serde_json::Value) -> isize {
    fn omitted(value: &serde_json::Value, in_file: bool) -> isize {
        match value {
            serde_json::Value::Array(items) => sum(items.iter(), in_file),
            serde_json::Value::Object(fields) => {
                match fields.get("type").and_then(serde_json::Value::as_str) {
                    Some("tool_use" | "tool_result") => 0,
                    Some(
                        "image" | "document" | "image_url" | "input_image" | "file" | "input_file",
                    ) => sum(fields.values(), true),
                    _ => sum(fields.values(), in_file),
                }
            }
            serde_json::Value::String(text) if in_file => {
                let data = text
                    .split_once(";base64,")
                    .map_or(text.as_str(), |(_, data)| data);
                AttachmentKey::from_url(data).map_or(0, |key| {
                    isize::try_from(key.encoded_len())
                        .unwrap_or(isize::MAX)
                        .saturating_sub_unsigned(data.len())
                })
            }
            _ => 0,
        }
    }
    fn sum<'a>(values: impl Iterator<Item = &'a serde_json::Value>, in_file: bool) -> isize {
        values.fold(0, |total, value| {
            total.saturating_add(omitted(value, in_file))
        })
    }
    omitted(body, false)
}

fn check_limits(name: &str, media_type: &str, encoded_len: usize) -> Result<(), AttachmentError> {
    if name.trim().is_empty() {
        return Err(AttachmentError::MissingName);
    }
    if name.len() > 1024 {
        return Err(AttachmentError::NameTooLong);
    }
    if encoded_len == 0 {
        return Err(AttachmentError::Empty);
    }
    if encoded_len > MAX_ATTACHMENT_ENCODED_BYTES {
        return Err(AttachmentError::TooLarge);
    }
    if !matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "application/pdf" | "text/plain"
    ) {
        return Err(AttachmentError::Unsupported);
    }
    Ok(())
}

fn content(name: &str, media_type: &str, data: DocumentSourceKind) -> UserContent {
    let metadata = Some(serde_json::json!({"gents_attachment": name}));
    if let Some(media_type) = ImageMediaType::from_mime_type(media_type) {
        UserContent::Image(Image {
            data,
            media_type: Some(media_type),
            detail: Some(ImageDetail::Auto),
            additional_params: metadata,
        })
    } else {
        UserContent::Document(Document {
            data,
            media_type: Some(if media_type == "application/pdf" {
                DocumentMediaType::Pdf
            } else {
                DocumentMediaType::Txt
            }),
            additional_params: metadata,
        })
    }
}

/// The name, media type and source of each attachment a user message holds.
fn named_parts(
    message: &Message,
) -> impl Iterator<Item = (&str, &'static str, &DocumentSourceKind)> {
    let content = match message {
        Message::User { content } => content.as_slice(),
        _ => &[],
    };
    content.iter().filter_map(|part| {
        let (data, params, mime) = match part {
            UserContent::Image(i) => (
                &i.data,
                &i.additional_params,
                match i.media_type {
                    Some(ImageMediaType::Png) => "image/png",
                    Some(ImageMediaType::Jpeg) => "image/jpeg",
                    Some(ImageMediaType::Gif) => "image/gif",
                    Some(ImageMediaType::Webp) => "image/webp",
                    _ => return None,
                },
            ),
            UserContent::Document(d) => (
                &d.data,
                &d.additional_params,
                match d.media_type {
                    Some(DocumentMediaType::Pdf) => "application/pdf",
                    Some(DocumentMediaType::Txt) => "text/plain",
                    _ => return None,
                },
            ),
            _ => return None,
        };
        let name = params.as_ref()?.get("gents_attachment")?.as_str()?;
        Some((name, mime, data))
    })
}

impl RequestAttachment {
    pub fn is_well_formed(&self) -> bool {
        check_limits(&self.name, &self.media_type, self.data.len()).is_ok()
    }

    pub fn validate(&self) -> Result<(), AttachmentError> {
        self.decoded().map(drop)
    }

    pub fn freeze(self) -> Result<AttachmentFile, AttachmentError> {
        let AttachmentKey { digest, size } = AttachmentKey::of(&self.decoded()?);
        Ok(AttachmentFile {
            reference: AttachmentReference {
                name: self.name,
                media_type: self.media_type,
                digest,
                size,
            },
            data: self.data,
        })
    }

    fn decoded(&self) -> Result<Vec<u8>, AttachmentError> {
        check_limits(&self.name, &self.media_type, self.data.len())?;
        let bytes = STANDARD
            .decode(&self.data)
            .map_err(|_| AttachmentError::InvalidEncoding)?;
        if STANDARD.encode(&bytes) != self.data {
            return Err(AttachmentError::NonCanonicalEncoding);
        }
        if self.media_type == "text/plain" {
            std::str::from_utf8(&bytes).map_err(|_| AttachmentError::TextNotUtf8)?;
        }
        Ok(bytes)
    }

    /// Lean `sniffedMediaType`: the type is the bytes' signature, never the name's.
    pub fn from_bytes(name: &str, bytes: &[u8]) -> Result<Self, AttachmentError> {
        let attachment = Self {
            name: name.into(),
            media_type: sniffed_media_type(bytes).unwrap_or_default().into(),
            data: STANDARD.encode(bytes),
        };
        attachment.validate()?;
        Ok(attachment)
    }

    pub fn to_content(&self) -> UserContent {
        content(
            &self.name,
            &self.media_type,
            DocumentSourceKind::Base64(self.data.clone()),
        )
    }

    pub fn from_message(message: &Message) -> Vec<Self> {
        named_parts(message)
            .filter_map(|(name, media_type, data)| {
                let DocumentSourceKind::Base64(data) = data else {
                    return None;
                };
                Some(Self {
                    name: name.into(),
                    media_type: media_type.into(),
                    data: data.clone(),
                })
            })
            .collect()
    }
}

fn sniffed_media_type(bytes: &[u8]) -> Option<&'static str> {
    let webp = bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP");
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if webp {
        Some("image/webp")
    } else if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else {
        None
    }
}

impl super::RequestInput {
    pub fn attachments_well_formed(&self) -> bool {
        self.attachments.iter().all(|a| a.validate().is_ok())
            && within_limits(self.attachments.iter().map(|a| a.key().encoded_len()))
    }

    pub fn validate_attachments(&self) -> Result<(), AttachmentError> {
        self.attachments_well_formed()
            .then_some(())
            .ok_or(AttachmentError::LimitsExceeded)
    }
}

fn within_limits(encoded_lengths: impl ExactSizeIterator<Item = usize>) -> bool {
    encoded_lengths.len() <= MAX_ATTACHMENTS
        && encoded_lengths.sum::<usize>() <= MAX_TOTAL_ATTACHMENT_ENCODED_BYTES
}

fn check_message_limits(attachments: &[RequestAttachment]) -> Result<(), AttachmentError> {
    (attachments.iter().all(RequestAttachment::is_well_formed)
        && within_limits(attachments.iter().map(|a| a.data.len())))
    .then_some(())
    .ok_or(AttachmentError::LimitsExceeded)
}

/// The names one message signs for its files, and the files themselves.
fn freeze_all(
    attachments: Vec<RequestAttachment>,
) -> Result<(Vec<AttachmentReference>, Vec<AttachmentFile>), AttachmentError> {
    check_message_limits(&attachments)?;
    let files = attachments
        .into_iter()
        .map(RequestAttachment::freeze)
        .collect::<Result<Vec<_>, _>>()?;
    Ok((
        files.iter().map(|file| file.reference.clone()).collect(),
        files,
    ))
}

impl super::RequestInput<RequestAttachment> {
    pub fn validate_attachments(&self) -> Result<(), AttachmentError> {
        check_message_limits(&self.attachments)?;
        self.attachments
            .iter()
            .try_for_each(RequestAttachment::validate)
    }

    /// Splits the input into the form a request signs and the files its session
    /// stores.
    pub fn freeze(self) -> Result<(super::RequestInput, Vec<AttachmentFile>), AttachmentError> {
        let (attachments, files) = freeze_all(self.attachments)?;
        let input = super::RequestInput {
            session_creation: self.session_creation,
            selected_skill_ids: self.selected_skill_ids,
            cwd: self.cwd,
            initial_title: self.initial_title,
            started_by: self.started_by,
            queue: self.queue,
            goal_continuation: self.goal_continuation,
            goal_assignment: self.goal_assignment,
            question_reply: self.question_reply,
            captured_context: self.captured_context,
            attachments,
            unrestricted_run: self.unrestricted_run,
        };
        Ok((input, files))
    }
}

impl super::AuthoredRequestInput<RequestAttachment> {
    pub fn freeze(
        self,
    ) -> Result<(super::AuthoredRequestInput, Vec<AttachmentFile>), AttachmentError> {
        let (attachments, files) = freeze_all(self.attachments)?;
        let input = super::AuthoredRequestInput {
            selected_skill_ids: self.selected_skill_ids,
            captured_context: self.captured_context,
            attachments,
        };
        Ok((input, files))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_signed_input_names_its_files_and_keeps_their_exact_bytes() {
        let attachment = RequestAttachment {
            name: "résumé.txt".into(),
            media_type: "text/plain".into(),
            data: STANDARD.encode("unsaved text\n"),
        };
        attachment.validate().unwrap();
        let (input, files) = crate::request_input::RequestInput {
            attachments: vec![attachment.clone()],
            ..Default::default()
        }
        .freeze()
        .unwrap();
        assert_eq!(files[0].data(), attachment.data);
        assert_eq!(input.attachments, [files[0].reference().clone()]);
        let native = input.authored_message("").unwrap();
        assert_eq!(
            AttachmentReference::from_message(&native),
            input.attachments
        );
        let Message::User { content } = native else {
            panic!()
        };
        assert_eq!(content.len(), 1);
        let encoded = serde_json::to_string(&input).unwrap();
        assert!(!encoded.contains(&attachment.data));
        let decoded: crate::request_input::RequestInput = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, input);
        assert_eq!(input.for_fresh_session().attachments, input.attachments);
        assert_eq!(input.reissued("source").attachments, input.attachments);
    }
    const DIGEST: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

    fn file(media_type: &str, bytes: &[u8]) -> RequestAttachment {
        RequestAttachment {
            name: "report".into(),
            media_type: media_type.into(),
            data: STANDARD.encode(bytes),
        }
    }

    #[test]
    fn a_key_survives_its_url() {
        let key = AttachmentKey {
            digest: DIGEST.into(),
            size: 4_194_306,
        };
        assert_eq!(key.url(), format!("gents-attachment:{DIGEST}:4194306"));
        assert_eq!(AttachmentKey::from_url(&key.url()), Some(key));
        for other in [
            "gents-attachment:ABC:1".to_owned(),
            format!("gents-attachment:{}:1", DIGEST.to_uppercase()),
            format!("gents-attachment:{DIGEST}"),
            format!("gents-attachment:{DIGEST}:"),
            format!("gents-attachment:{DIGEST}:+1"),
            format!("gents-attachment:{DIGEST}:01"),
            format!("gents-attachment:{DIGEST}:1 and more"),
            format!("gents-attachment:{DIGEST}:1:1"),
            format!("gents-attachment:{DIGEST}:0"),
            format!("gents-attachment:{DIGEST}:4194307"),
            format!("see gents-attachment:{DIGEST}:1"),
            format!("https://example.com/{DIGEST}:1"),
        ] {
            assert_eq!(AttachmentKey::from_url(&other), None, "{other}");
        }
    }

    #[test]
    fn freezing_hashes_the_raw_bytes() {
        let attachment = file("text/plain", b"unsaved text\n");
        let frozen = attachment.clone().freeze().unwrap();
        let reference = frozen.reference().clone();
        assert_eq!(
            reference.digest,
            blake3::hash(b"unsaved text\n").to_hex().as_str()
        );
        assert_eq!(reference.size, 13);
        assert_eq!(frozen.data(), attachment.data);
        assert_eq!(reference.key().encoded_len(), attachment.data.len());
        let message = Message::User {
            content: vec![reference.to_content(), UserContent::text("read it")],
        };
        assert_eq!(
            AttachmentReference::from_message(&message),
            vec![reference.clone()]
        );
        assert!(RequestAttachment::from_message(&message).is_empty());
        assert_eq!(reference.open(attachment.data.clone()), attachment);
        assert!(file("text/plain", b"\xff").freeze().is_err());
    }

    #[test]
    fn a_reference_has_the_limits_of_its_file() {
        let mut oversized = file("application/pdf", &vec![b'x'; 4_194_307]);
        assert!(matches!(
            oversized.clone().freeze(),
            Err(AttachmentError::TooLarge)
        ));
        let reference = |attachment: RequestAttachment| AttachmentReference {
            name: attachment.name,
            media_type: attachment.media_type,
            digest: DIGEST.into(),
            size: STANDARD.decode(attachment.data).unwrap().len(),
        };
        assert!(matches!(
            reference(oversized.clone()).validate(),
            Err(AttachmentError::TooLarge)
        ));
        oversized.data = STANDARD.encode(vec![b'x'; 4_194_306]);
        oversized.clone().freeze().unwrap();
        let largest = reference(oversized);
        largest.validate().unwrap();

        for attachment in [
            file("text/plain", b""),
            file("application/zip", b"PK"),
            RequestAttachment {
                name: " ".into(),
                ..file("text/plain", b"x")
            },
            RequestAttachment {
                name: "n".repeat(1025),
                ..file("text/plain", b"x")
            },
        ] {
            assert_eq!(
                reference(attachment.clone())
                    .validate()
                    .unwrap_err()
                    .to_string(),
                attachment.validate().unwrap_err().to_string()
            );
        }
        for size in [usize::MAX, 3 << (usize::BITS - 2)] {
            assert!(matches!(
                AttachmentReference {
                    size,
                    ..largest.clone()
                }
                .validate(),
                Err(AttachmentError::TooLarge)
            ));
        }
        for digest in ["", &DIGEST[1..], &DIGEST.to_uppercase()] {
            assert!(matches!(
                AttachmentReference {
                    digest: digest.into(),
                    ..largest.clone()
                }
                .validate(),
                Err(AttachmentError::InvalidDigest)
            ));
        }
    }

    #[test]
    fn omitted_bytes_restore_the_original_length() {
        for bytes in [&b"tiny"[..], &[7; 5_000]] {
            let frozen = file("application/pdf", bytes).freeze().unwrap();
            let body = |data: &str| {
                serde_json::json!({"messages": [
                    {"role": "user", "content": [
                        {"type": "text", "text": frozen.reference().key().url()},
                        {"type": "document", "source": {"type": "base64",
                            "media_type": "application/pdf", "data": data}},
                        {"type": "image_url", "image_url": {
                            "url": format!("data:image/png;base64,{data}")}},
                        {"type": "input_file", "filename": "document.pdf",
                            "file_data": format!("data:application/pdf;base64,{data}")},
                    ]},
                ]})
            };
            let length = |body: &serde_json::Value| body.to_string().len() as isize;
            let sent = body(frozen.data());
            let named = body(&frozen.reference().key().url());
            assert_eq!(omitted_attachment_bytes(&sent), 0);
            assert_eq!(
                length(&named) + omitted_attachment_bytes(&named),
                length(&sent)
            );
            for tool in ["tool_use", "tool_result"] {
                let repeated = serde_json::json!({"type": tool, "content": named.clone()});
                assert_eq!(omitted_attachment_bytes(&repeated), 0);
            }
        }
    }
    #[test]
    fn binary_codec_rejects_noncanonical_base64_and_non_utf8_text() {
        for data in ["%%bad", "/w=="] {
            assert!(RequestAttachment {
                name: "file.txt".into(),
                media_type: "text/plain".into(),
                data: data.into()
            }
            .validate()
            .is_err());
        }
    }
}
