use anyhow::{bail, Result};
use serde_json::Value;

use gents_store::graphql::escape_graphql_string;

pub fn validate_input(
    schema: &str,
    required: bool,
    filled: bool,
    value: Option<&Value>,
) -> Result<()> {
    if filled {
        if value.is_some() {
            bail!("runtime-filled field must not be supplied");
        }
        return Ok(());
    }
    match value {
        None if required => bail!("required field missing"),
        None => Ok(()),
        Some(value) => normalize_value(schema, value).map(|_| ()),
    }
}

enum ScalarKind {
    StringLike,
    Int,
    Float32,
    Float64,
    Boolean,
}

fn scalar_kind(base: &str) -> Option<ScalarKind> {
    match base {
        "String" | "ID" | "DateTime" | "Blob" => Some(ScalarKind::StringLike),
        "Int" => Some(ScalarKind::Int),
        "Float32" => Some(ScalarKind::Float32),
        "Float64" | "Float" => Some(ScalarKind::Float64),
        "Boolean" => Some(ScalarKind::Boolean),
        _ => None,
    }
}

fn parse_json_number(text: &str) -> Option<serde_json::Number> {
    if text.is_empty() || text.trim() != text {
        return None;
    }
    serde_json::from_str::<serde_json::Number>(text).ok()
}

fn json_number_is_zero(text: &str) -> bool {
    let significand = text.split(['e', 'E']).next().unwrap_or(text);
    !significand.bytes().any(|byte| matches!(byte, b'1'..=b'9'))
}

fn parse_filled_float(text: &str, float32: bool) -> Option<serde_json::Number> {
    let number = parse_json_number(text)?;
    let is_zero = json_number_is_zero(text);
    if !text.contains(['.', 'e', 'E']) {
        let int = number
            .as_i64()
            .map(i128::from)
            .or_else(|| number.as_u64().map(i128::from))?;
        let value = if float32 {
            let narrow = int as f32;
            if !narrow.is_finite() || (narrow as i128) != int {
                return None;
            }
            document::encoding::widen_f32(narrow)
        } else {
            let wide = int as f64;
            if !wide.is_finite() || (wide as i128) != int {
                return None;
            }
            wide
        };
        return serde_json::Number::from_f64(value);
    }
    let wide = number.as_f64()?;
    if !wide.is_finite() || (!is_zero && wide == 0.0) {
        return None;
    }
    let value = if float32 {
        let narrow = wide as f32;
        if !narrow.is_finite() || (!is_zero && narrow == 0.0) {
            return None;
        }
        document::encoding::widen_f32(narrow)
    } else {
        wide
    };
    serde_json::Number::from_f64(value)
}

pub(crate) fn filled_value(schema: &str, text: String) -> Result<Value> {
    let base = schema.trim_end_matches('!');
    match scalar_kind(base) {
        Some(ScalarKind::StringLike) => Ok(Value::String(text)),
        Some(ScalarKind::Int) => parse_json_number(&text)
            .and_then(|number| number.as_i64())
            .map(|value| Value::Number(value.into()))
            .ok_or_else(|| {
                anyhow::anyhow!("runtime-filled value `{text}` does not match `{schema}`")
            }),
        Some(ScalarKind::Float32) => parse_filled_float(&text, true)
            .map(Value::Number)
            .ok_or_else(|| {
                anyhow::anyhow!("runtime-filled value `{text}` does not match `{schema}`")
            }),
        Some(ScalarKind::Float64) => parse_filled_float(&text, false)
            .map(Value::Number)
            .ok_or_else(|| {
                anyhow::anyhow!("runtime-filled value `{text}` does not match `{schema}`")
            }),
        Some(ScalarKind::Boolean) => match text.as_str() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => bail!("runtime-filled value `{text}` does not match `{schema}`"),
        },
        None => bail!("runtime-filled field `{schema}` is not a supported scalar type"),
    }
}

pub(super) fn normalize_value(schema: &str, value: &Value) -> Result<Value> {
    let nullable = !schema.ends_with('!');
    if value.is_null() {
        if !nullable {
            bail!("null is not allowed for `{schema}`");
        }
        return Ok(Value::Null);
    }
    let base = schema.trim_end_matches('!');
    if let Some(item) = base.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let values = value
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("expected `{schema}`"))?;
        if values.is_empty() {
            if !nullable {
                bail!("empty nonnullable lists cannot be written by DefraDB");
            }
            return Ok(Value::Null);
        }
        let normalized = values
            .iter()
            .map(|v| normalize_value(item, v))
            .collect::<Result<Vec<_>>>()?;
        return Ok(Value::Array(normalized));
    }
    if base == "JSON" {
        reject_empty_json_arrays(value)?;
        return Ok(value.clone());
    }
    match (scalar_kind(base), value) {
        (Some(ScalarKind::StringLike), Value::String(_)) => Ok(value.clone()),
        (Some(ScalarKind::Int), Value::Number(number)) if number.as_i64().is_some() => {
            Ok(value.clone())
        }
        (Some(ScalarKind::Float32), Value::Number(number)) => {
            let text = number.to_string();
            let normalized = parse_filled_float(&text, true).ok_or_else(|| {
                anyhow::anyhow!("number `{text}` cannot be represented faithfully as `{schema}`")
            })?;
            Ok(Value::Number(normalized))
        }
        (Some(ScalarKind::Float64), Value::Number(number)) => {
            let text = number.to_string();
            let normalized = parse_filled_float(&text, false).ok_or_else(|| {
                anyhow::anyhow!("number `{text}` cannot be represented faithfully as `{schema}`")
            })?;
            Ok(Value::Number(normalized))
        }
        (Some(ScalarKind::Boolean), Value::Bool(_)) => Ok(value.clone()),
        _ => bail!("expected native JSON value matching `{schema}`; values are not coerced"),
    }
}

fn render_normalized(schema: &str, value: &Value) -> Result<String> {
    if value.is_null() {
        return Ok("null".into());
    }
    let base = schema.trim_end_matches('!');
    if let Some(item) = base.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let values = value
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("expected `{schema}`"))?;
        return Ok(format!(
            "[{}]",
            values
                .iter()
                .map(|v| render_normalized(item, v))
                .collect::<Result<Vec<_>>>()?
                .join(", ")
        ));
    }
    if base == "JSON" {
        return Ok(gents_protocol::graphql::graphql_input_literal(value)?);
    }
    match value {
        Value::String(text) => Ok(format!("\"{}\"", escape_graphql_string(text))),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(flag) => Ok(flag.to_string()),
        _ => bail!("expected native JSON value matching `{schema}`; values are not coerced"),
    }
}

pub(super) fn normalize_and_render(schema: &str, value: &Value) -> Result<(String, Value)> {
    let normalized = normalize_value(schema, value)?;
    let rendered = render_normalized(schema, &normalized)?;
    Ok((rendered, normalized))
}

pub(super) fn literal(schema: &str, value: &Value) -> Result<String> {
    normalize_and_render(schema, value).map(|(rendered, _)| rendered)
}

// The shared mutation renderer maps empty lists to null. A JSON scalar must not
// silently change its contents, so reject that case before delegating rendering.
fn reject_empty_json_arrays(value: &Value) -> Result<()> {
    match value {
        Value::Array(values) => {
            if values.is_empty() {
                bail!(
                    "empty JSON arrays cannot be represented in a DefraDB mutation without changing the value"
                );
            }
            values.iter().try_for_each(reject_empty_json_arrays)
        }
        Value::Object(fields) => fields.values().try_for_each(reject_empty_json_arrays),
        _ => Ok(()),
    }
}
