//! Deterministic JSON syntax healer for malformed top-level tool-call
//! arguments (`PromptAssembly.JsonSyntaxHeal`).
//!
//! Heals empty strings, bounded double-encoded JSON string objects, markdown
//! code fences, raw control characters inside strings, trailing commas, stray
//! unmatched closers, and missing closing braces/brackets when all strings are
//! properly terminated. Unterminated string literals (typical of `max_tokens`
//! truncation) always fail closed as `HealKind::Unrecoverable`.

use serde_json::{Map, Value};

/// Lean `PromptAssembly.JsonSyntaxHeal.HealKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HealKind {
    Exact,
    Empty,
    UnwrappedString,
    FenceStripped,
    Balanced,
    Unrecoverable,
}

impl HealKind {
    /// Lean `PromptAssembly.JsonSyntaxHeal.healKindName`.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Empty => "empty",
            Self::UnwrappedString => "unwrappedString",
            Self::FenceStripped => "fenceStripped",
            Self::Balanced => "balanced",
            Self::Unrecoverable => "unrecoverable",
        }
    }
}

fn is_info_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Lean `PromptAssembly.JsonSyntaxHeal.stripMarkdownFence`.
fn strip_markdown_fence(s: &str) -> &str {
    let trimmed = s.trim();
    let without_open = if let Some(rest) = trimmed.strip_prefix("```") {
        if let Some(nl) = rest.find('\n') {
            let info = rest[..nl].trim();
            if info.is_empty() || info.chars().all(is_info_char) {
                &rest[nl + 1..]
            } else {
                rest
            }
        } else if let Some(after_json) = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
        {
            after_json
        } else {
            rest
        }
    } else {
        trimmed
    };
    let without_open = without_open.trim();
    without_open
        .strip_suffix("```")
        .unwrap_or(without_open)
        .trim()
}

fn trim_trailing_comma(out: &mut String) {
    while out.ends_with(char::is_whitespace) {
        out.pop();
    }
    if out.ends_with(',') {
        out.pop();
        while out.ends_with(char::is_whitespace) {
            out.pop();
        }
    }
}

/// Lean `PromptAssembly.JsonSyntaxHeal.closeAndClean`.
fn close_and_clean(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len() + 8);
    let mut stack: Vec<char> = Vec::new();
    let mut in_str = false;
    let mut esc = false;

    for c in s.chars() {
        if in_str {
            if esc {
                out.push(c);
                esc = false;
            } else if c == '\\' {
                out.push(c);
                esc = true;
            } else if c == '"' {
                out.push(c);
                in_str = false;
            } else if c == '\n' {
                out.push_str("\\n");
            } else if c == '\r' {
                out.push_str("\\r");
            } else if c == '\t' {
                out.push_str("\\t");
            } else if (c as u32) < 0x20 {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            } else {
                out.push(c);
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '{' => {
                stack.push('}');
                out.push(c);
            }
            '[' => {
                stack.push(']');
                out.push(c);
            }
            '}' | ']' => {
                trim_trailing_comma(&mut out);
                if stack.last().copied() == Some(c) {
                    stack.pop();
                    out.push(c);
                } else if stack.contains(&c) {
                    while let Some(close) = stack.pop() {
                        out.push(close);
                        if close == c {
                            break;
                        }
                    }
                }
            }
            _ => out.push(c),
        }
    }

    if in_str {
        return None;
    }
    trim_trailing_comma(&mut out);
    while let Some(close) = stack.pop() {
        out.push(close);
    }
    Some(out)
}

fn unwrap_object(depth: usize, value: Value) -> Option<Value> {
    match value {
        Value::Object(fields) => Some(Value::Object(fields)),
        Value::String(inner) if depth > 0 => {
            let trimmed = inner.trim();
            if !(trimmed.starts_with('{') || trimmed.starts_with("```")) {
                return None;
            }
            let stripped = strip_markdown_fence(trimmed);
            let parsed = serde_json::from_str::<Value>(stripped).ok().or_else(|| {
                let fixed = close_and_clean(stripped)?;
                serde_json::from_str::<Value>(&fixed).ok()
            })?;
            unwrap_object(depth - 1, parsed)
        }
        _ => None,
    }
}

fn accept_parsed(kind: HealKind, value: Value) -> Option<(HealKind, Value)> {
    match value {
        Value::Object(fields) => Some((kind, Value::Object(fields))),
        Value::String(inner) => {
            let obj = unwrap_object(2, Value::String(inner))?;
            let resolved_kind = if kind == HealKind::Exact {
                HealKind::UnwrappedString
            } else {
                kind
            };
            Some((resolved_kind, obj))
        }
        _ => None,
    }
}

/// Lean `PromptAssembly.JsonSyntaxHeal.healObject`.
pub(super) fn heal_json_object(raw: &str) -> (HealKind, Option<Value>) {
    let s = raw.trim();
    if s.is_empty() {
        return (HealKind::Empty, Some(Value::Object(Map::new())));
    }
    if let Some((kind, obj)) = serde_json::from_str::<Value>(s)
        .ok()
        .and_then(|value| accept_parsed(HealKind::Exact, value))
    {
        return (kind, Some(obj));
    }
    let s2 = strip_markdown_fence(s);
    if s2 != s {
        if let Some((kind, obj)) = serde_json::from_str::<Value>(s2)
            .ok()
            .and_then(|value| accept_parsed(HealKind::FenceStripped, value))
        {
            return (kind, Some(obj));
        }
    }
    if let Some((kind, obj)) = close_and_clean(s2)
        .and_then(|fixed| serde_json::from_str::<Value>(&fixed).ok())
        .and_then(|value| accept_parsed(HealKind::Balanced, value))
    {
        return (kind, Some(obj));
    }
    (HealKind::Unrecoverable, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::family::Json;

    #[test]
    fn production_json_syntax_healer_follows_the_lean_model() {
        use gents_lean_vocab::families::contracts_prompt_assembly_json_syntax_heal::{
            replay, JsonSyntaxHealInput, JsonSyntaxHealOutput,
        };
        replay(|case: &JsonSyntaxHealInput| {
            let (kind, healed) = heal_json_object(&case.raw);
            JsonSyntaxHealOutput {
                kind: kind.as_str().to_owned(),
                healed: healed.map(Json),
            }
        });
    }
}
