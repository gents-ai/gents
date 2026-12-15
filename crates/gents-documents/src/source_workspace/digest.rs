//! What a workspace's digest covers and the bytes it is computed over (Lean
//! `SourceWorkspace.digestInput`, `digestPreimage`): the kind, the canonical
//! spec and each file's path and content hash. Tags, names and timestamps are
//! absent, so relabelling a workspace never invalidates its build.

use std::fmt::Write as _;

use gents_protocol::file_changes::content_hash;
use serde_json::Value;

use super::SourceKind;

/// The canonical form of a stored spec: the JSON object with its keys in
/// code-point order at every depth and no insignificant whitespace, spelled
/// as the model spells it. A spec that is not a JSON object has none, and
/// neither has one holding a number that is not an integer: the model fixes
/// no spelling for it.
pub fn canonical_spec(spec: &Value) -> Option<String> {
    let mut canonical = String::new();
    (spec.is_object() && write_canonical(spec, &mut canonical)).then_some(canonical)
}

fn write_canonical(value: &Value, out: &mut String) -> bool {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) if number.is_i64() || number.is_u64() => {
            write!(out, "{number}").expect("write to string");
        }
        Value::Number(_) => return false,
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if !write_canonical(item, out) {
                    return false;
                }
            }
            out.push(']');
        }
        Value::Object(fields) => {
            let mut fields: Vec<(&String, &Value)> = fields.iter().collect();
            fields.sort_unstable_by_key(|(key, _)| *key);
            out.push('{');
            for (index, (key, field)) in fields.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                if !write_canonical(field, out) {
                    return false;
                }
            }
            out.push('}');
        }
    }
    true
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            control if u32::from(control) < 0x20 => {
                write!(out, "\\u{:04x}", u32::from(control)).expect("write to string");
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

/// The bytes the digest is the SHA-256 of: the canonical JSON of
/// `{"files": [{"hash", "path"}…], "kind", "spec"}`, the files by path and
/// then by content hash. `files` are `(path, content hash)`.
pub fn digest_preimage<'a>(
    kind: SourceKind,
    spec: &Value,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    let spec = canonical_spec(spec)?;
    let mut files: Vec<(&str, &str)> = files.into_iter().collect();
    files.sort_unstable();
    let mut preimage = String::from("{\"files\":[");
    for (index, (path, hash)) in files.into_iter().enumerate() {
        if index > 0 {
            preimage.push(',');
        }
        preimage.push_str("{\"hash\":");
        write_string(hash, &mut preimage);
        preimage.push_str(",\"path\":");
        write_string(path, &mut preimage);
        preimage.push('}');
    }
    write!(
        preimage,
        "],\"kind\":\"{}\",\"spec\":{spec}}}",
        kind.as_str()
    )
    .expect("write to string");
    Some(preimage)
}

/// `sha256:` and the lowercase hex of the hash of [`digest_preimage`].
pub fn source_digest<'a>(
    kind: SourceKind,
    spec: &Value,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    digest_preimage(kind, spec, files).map(|preimage| content_hash(preimage.as_bytes()))
}
