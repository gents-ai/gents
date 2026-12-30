use serde_json::{Map, Value};

const MAX_NESTING_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HealKind {
    Exact,
    Empty,
    UnwrappedString,
    FenceStripped,
    Cleaned,
    Unrecoverable,
}

impl HealKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Empty => "empty",
            Self::UnwrappedString => "unwrappedString",
            Self::FenceStripped => "fenceStripped",
            Self::Cleaned => "cleaned",
            Self::Unrecoverable => "unrecoverable",
        }
    }
}

const fn is_json_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn trim_json_ws(s: &str) -> &str {
    s.trim_matches(is_json_whitespace)
}

const fn is_info_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn strip_markdown_fence(s: &str) -> &str {
    let trimmed = trim_json_ws(s);
    let without_open = if let Some(rest) = trimmed.strip_prefix("```") {
        let strip_inline = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        if let Some(nl) = rest.find('\n') {
            let info = trim_json_ws(&rest[..nl]);
            if info.is_empty() || info.chars().all(is_info_char) {
                &rest[nl + 1..]
            } else {
                strip_inline
            }
        } else {
            strip_inline
        }
    } else {
        trimmed
    };
    let without_open = trim_json_ws(without_open);
    let without_close = without_open.strip_suffix("```").unwrap_or(without_open);
    trim_json_ws(without_close)
}

const fn is_simple_json_escape(c: char) -> bool {
    matches!(c, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't')
}

fn has_four_hex(s: &str) -> bool {
    s.as_bytes()
        .get(..4)
        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
}

fn escape_control(out: &mut String, c: char) {
    match c {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{0008}' => out.push_str("\\b"),
        '\u{000c}' => out.push_str("\\f"),
        _ => {
            use std::fmt::Write as _;
            let _ = write!(out, "\\u{:04x}", c as u32);
        }
    }
}

fn trim_trailing_comma(out: &mut String) {
    let ws_trimmed = out.trim_end_matches(is_json_whitespace);
    let Some(before_comma) = ws_trimmed.strip_suffix(',') else {
        return;
    };
    let before_comma_trimmed = before_comma.trim_end_matches(is_json_whitespace);
    match before_comma_trimmed.as_bytes().last().copied() {
        None | Some(b'{' | b'[' | b',') => {}
        Some(_) => out.truncate(before_comma_trimmed.len()),
    }
}

pub(crate) fn clean_json_text(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len() + 8);
    let mut stack: Vec<char> = Vec::new();
    let mut open_braces: usize = 0;
    let mut open_brackets: usize = 0;
    let mut in_str = false;

    let mut chars = s.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        if in_str {
            if c == '\\' {
                match chars.peek().copied() {
                    Some((_, next)) if is_simple_json_escape(next) => {
                        chars.next();
                        out.push('\\');
                        out.push(next);
                    }
                    Some((next_idx, 'u')) if has_four_hex(&s[next_idx + 1..]) => {
                        chars.next();
                        out.push_str("\\u");
                    }
                    _ => out.push_str("\\\\"),
                }
            } else if c == '"' {
                in_str = false;
                out.push('"');
            } else if (c as u32) < 0x20 {
                escape_control(&mut out, c);
            } else {
                out.push(c);
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push('"');
            }
            '{' => {
                if stack.len() >= MAX_NESTING_DEPTH {
                    return None;
                }
                open_braces += 1;
                stack.push('}');
                out.push('{');
            }
            '[' => {
                if stack.len() >= MAX_NESTING_DEPTH {
                    return None;
                }
                open_brackets += 1;
                stack.push(']');
                out.push('[');
            }
            '}' => {
                if stack.last().copied() == Some('}') {
                    trim_trailing_comma(&mut out);
                    stack.pop();
                    open_braces -= 1;
                    out.push('}');
                } else if open_braces > 0 {
                    trim_trailing_comma(&mut out);
                    while let Some(top) = stack.pop() {
                        if top == '}' {
                            open_braces -= 1;
                        } else if top == ']' {
                            open_brackets -= 1;
                        }
                        out.push(top);
                        if top == '}' {
                            break;
                        }
                    }
                } else {
                    out.push(' ');
                }
            }
            ']' => {
                if stack.last().copied() == Some(']') {
                    trim_trailing_comma(&mut out);
                    stack.pop();
                    open_brackets -= 1;
                    out.push(']');
                } else if open_brackets > 0 {
                    trim_trailing_comma(&mut out);
                    while let Some(top) = stack.pop() {
                        if top == '}' {
                            open_braces -= 1;
                        } else if top == ']' {
                            open_brackets -= 1;
                        }
                        out.push(top);
                        if top == ']' {
                            break;
                        }
                    }
                } else {
                    out.push(' ');
                }
            }
            _ => out.push(c),
        }
    }

    if in_str || !stack.is_empty() {
        return None;
    }
    Some(out)
}

fn unwrap_object<F>(depth: usize, value: Value, parse: &mut F) -> Option<(Value, bool)>
where
    F: FnMut(&str) -> Option<Value>,
{
    match value {
        Value::Object(fields) => Some((Value::Object(fields), false)),
        Value::String(inner) if depth > 0 => {
            let trimmed = trim_json_ws(&inner);
            if !(trimmed.starts_with('{') || trimmed.starts_with('"') || trimmed.starts_with("```"))
            {
                return None;
            }
            let stripped = strip_markdown_fence(trimmed);
            let (next, cleaned_here) = match parse(stripped) {
                Some(value) => (value, false),
                None => {
                    let fixed = clean_json_text(stripped)?;
                    (parse(&fixed)?, true)
                }
            };
            let (obj, cleaned_below) = unwrap_object(depth - 1, next, parse)?;
            Some((obj, cleaned_here || cleaned_below))
        }
        _ => None,
    }
}

fn accept_parsed<F>(kind: HealKind, value: Value, parse: &mut F) -> Option<(HealKind, Value)>
where
    F: FnMut(&str) -> Option<Value>,
{
    match value {
        Value::Object(fields) => Some((kind, Value::Object(fields))),
        Value::String(inner) => {
            let (obj, cleaned_inner) = unwrap_object(2, Value::String(inner), parse)?;
            let resolved = if cleaned_inner {
                HealKind::Cleaned
            } else if kind == HealKind::Exact {
                HealKind::UnwrappedString
            } else {
                kind
            };
            Some((resolved, obj))
        }
        _ => None,
    }
}

fn heal_json_object_with_decoder<F>(raw: &str, parse: &mut F) -> (HealKind, Option<Value>)
where
    F: FnMut(&str) -> Option<Value>,
{
    let s = trim_json_ws(raw);
    if s.is_empty() {
        return (HealKind::Empty, Some(Value::Object(Map::new())));
    }
    if let Some((kind, obj)) =
        parse(s).and_then(|value| accept_parsed(HealKind::Exact, value, parse))
    {
        return (kind, Some(obj));
    }
    let s2 = strip_markdown_fence(s);
    if s2 != s {
        if let Some((kind, obj)) =
            parse(s2).and_then(|value| accept_parsed(HealKind::FenceStripped, value, parse))
        {
            return (kind, Some(obj));
        }
    }
    if let Some((kind, obj)) = clean_json_text(s2)
        .and_then(|fixed| parse(&fixed))
        .and_then(|value| accept_parsed(HealKind::Cleaned, value, parse))
    {
        return (kind, Some(obj));
    }
    (HealKind::Unrecoverable, None)
}

pub(crate) fn heal_json_object(raw: &str) -> (HealKind, Option<Value>) {
    heal_json_object_with_decoder(raw, &mut |text| serde_json::from_str::<Value>(text).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_stream::schema_argument_repair;
    use crate::tool::{parse_tool_args, with_provider_token_limit, ToolError, UnparseableArgsKind};
    use gents_lean_vocab::family::Json;

    #[test]
    fn production_json_syntax_healer_follows_the_lean_model() {
        use gents_lean_vocab::families::contracts_prompt_assembly_json_syntax_heal::{
            replay, JsonSyntaxHealInput, JsonSyntaxHealOutput,
        };
        replay(|case: &JsonSyntaxHealInput| {
            for observed in &case.parses {
                assert_eq!(
                    serde_json::from_str::<Value>(&observed.raw).ok(),
                    observed.accepted.then(|| observed.parsed.0.clone()),
                    "{}: native decoder premise {:?}",
                    case.name,
                    observed.raw
                );
            }
            let mut parse = |raw: &str| {
                assert!(
                    case.parses.iter().any(|observed| observed.raw == raw),
                    "{}: unmodeled native parse {raw:?}",
                    case.name
                );
                serde_json::from_str::<Value>(raw).ok()
            };
            let (kind, healed) = heal_json_object_with_decoder(&case.raw, &mut parse);
            JsonSyntaxHealOutput {
                kind: kind.as_str().to_owned(),
                healed: healed.map(Json),
            }
        });
    }

    #[test]
    fn healed_fenced_arguments_compose_with_schema_repair_and_truncated_calls_stay_truncated() {
        let raw = "```json\n{\"path\":\"C:\\data\",\"edits\":\"[{\\\"old\\\":\\\"a\\\",\\\"new\\\":\\\"b\\\"}]\",}\n```";
        let (kind, healed) = heal_json_object(raw);
        assert_eq!(kind, HealKind::Cleaned);
        let mut arguments = healed.expect("fenced object heals");
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "edits": { "type": "array", "items": { "type": "object" } }
            }
        });
        let paths = schema_argument_repair::repair_arguments(&schema, &mut arguments);
        assert_eq!(paths, vec!["/edits"]);
        assert_eq!(arguments["path"], "C:\\data");
        assert!(arguments["edits"].is_array());

        for truncated in [
            "{\"path\":\"a.rs\",",
            "{\"line\":12",
            "{\"edits\":[{\"old\":\"a\",\"new\":\"b\"},",
        ] {
            let (kind, healed) = heal_json_object(truncated);
            assert_eq!(kind, HealKind::Unrecoverable, "must not heal {truncated:?}");
            assert!(healed.is_none());
            let err = with_provider_token_limit(
                parse_tool_args::<serde_json::Value>(truncated)
                    .expect_err("truncated args remain unparseable"),
                true,
            );
            assert!(matches!(
                err,
                ToolError::UnparseableArgs {
                    kind: UnparseableArgsKind::Truncated,
                    ..
                }
            ));
        }
    }

    #[test]
    fn nesting_depth_exceeding_limit_fails_closed() {
        let deep = format!(
            "{}{}",
            "[".repeat(MAX_NESTING_DEPTH + 1),
            "]".repeat(MAX_NESTING_DEPTH + 1)
        );
        assert!(clean_json_text(&deep).is_none());
    }
}
