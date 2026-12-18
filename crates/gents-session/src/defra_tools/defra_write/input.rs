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
        Some(value) => literal(schema, value).map(|_| ()),
    }
}

enum ScalarKind {
    StringLike,
    Int,
    Float,
    Boolean,
}

fn scalar_kind(base: &str) -> Option<ScalarKind> {
    match base {
        "String" | "ID" | "DateTime" | "Blob" => Some(ScalarKind::StringLike),
        "Int" => Some(ScalarKind::Int),
        "Float32" | "Float64" | "Float" => Some(ScalarKind::Float),
        "Boolean" => Some(ScalarKind::Boolean),
        _ => None,
    }
}

pub(crate) fn filled_value(schema: &str, text: String) -> Result<Value> {
    let base = schema.trim_end_matches('!');
    match scalar_kind(base) {
        Some(ScalarKind::StringLike) => Ok(Value::String(text)),
        Some(ScalarKind::Int) => text
            .parse::<i64>()
            .map(|value| Value::Number(value.into()))
            .map_err(|_| {
                anyhow::anyhow!("runtime-filled value `{text}` does not match `{schema}`")
            }),
        Some(ScalarKind::Float) => text
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .and_then(serde_json::Number::from_f64)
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

pub(super) fn literal(schema: &str, value: &Value) -> Result<String> {
    let nullable = !schema.ends_with('!');
    if value.is_null() {
        if !nullable {
            bail!("null is not allowed for `{schema}`");
        }
        return Ok("null".into());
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
            return Ok("null".into());
        }
        return Ok(format!(
            "[{}]",
            values
                .iter()
                .map(|v| literal(item, v))
                .collect::<Result<Vec<_>>>()?
                .join(", ")
        ));
    }
    if base == "JSON" {
        return json_literal(value);
    }
    match (scalar_kind(base), value) {
        (Some(ScalarKind::StringLike), Value::String(text)) => {
            Ok(format!("\"{}\"", escape_graphql_string(text)))
        }
        (Some(ScalarKind::Int), Value::Number(number)) if number.as_i64().is_some() => {
            Ok(number.to_string())
        }
        (Some(ScalarKind::Float), Value::Number(number)) => Ok(number.to_string()),
        (Some(ScalarKind::Boolean), Value::Bool(value)) => Ok(value.to_string()),
        _ => bail!("expected native JSON value matching `{schema}`; values are not coerced"),
    }
}

fn json_literal(value: &Value) -> Result<String> {
    reject_empty_json_arrays(value)?;
    Ok(gents_protocol::graphql::graphql_input_literal(value)?)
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
