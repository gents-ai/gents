//! The session and request IDs a dispatch receipt carries.
//!
//! `agent new` and `agent message` answer with a receipt: one JSON object
//! whose top level has `session_id`, `request_id`, `tool_call_id` and
//! `status` as strings. When an older receipt is replaced by a short stub in
//! later history, the stub keeps the two IDs so the caller can still address
//! the session and request it started. Both stub renderers (the provider
//! history stub and the transcript stub) read the IDs through this module, so
//! one rule decides which values may appear in stub text.

/// Longest ID accepted, in bytes. Real IDs are 36 bytes.
pub const MAX_RECEIPT_ID_BYTES: usize = 128;

/// Longest body read as a receipt; larger results are never parsed (real receipts are under 1 KB).
pub const MAX_RECEIPT_BYTES: usize = 4096;

/// Keys a body must carry, all as strings, to count as a dispatch receipt.
const RECEIPT_KEYS: [&str; 4] = ["session_id", "request_id", "tool_call_id", "status"];

/// An ID that may be written into stub text and read back from it: 1 to
/// [`MAX_RECEIPT_ID_BYTES`] bytes of ASCII letters, digits, `-`, `_`, `.`
/// and `:`. Such a value holds no `,`, space or `]`, so it cannot run into
/// the stub fields around it.
pub fn valid_receipt_id(value: &str) -> bool {
    (1..=MAX_RECEIPT_ID_BYTES).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

/// The `(session_id, request_id)` of a dispatch receipt.
///
/// Both are `None` unless `text` is at most [`MAX_RECEIPT_BYTES`] long and is
/// a JSON object whose top level has every receipt key as a string. Each ID
/// is then kept only if it passes [`valid_receipt_id`]; the two are judged
/// separately. The rule reads only the body, never the tool name.
pub fn receipt_ids(text: &str) -> (Option<String>, Option<String>) {
    if text.len() > MAX_RECEIPT_BYTES {
        return (None, None);
    }
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) else {
        return (None, None);
    };
    let field = |key: &str| map.get(key).and_then(serde_json::Value::as_str);
    if RECEIPT_KEYS.iter().any(|key| field(key).is_none()) {
        return (None, None);
    }
    let checked = |key: &str| {
        field(key)
            .filter(|value| valid_receipt_id(value))
            .map(str::to_owned)
    };
    (checked("session_id"), checked("request_id"))
}

#[cfg(test)]
#[path = "receipt_ids_tests.rs"]
mod tests;
