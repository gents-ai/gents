use base64::Engine as _;
use rapidhash::RapidHashSet;
use serde_json::{Map, Value};

use super::MCP_PARAM_HEADER_PREFIX;

const BASE64_SENTINEL_PREFIX: &str = "=?base64?";
const BASE64_SENTINEL_SUFFIX: &str = "?=";
const JS_MAX_SAFE_INTEGER: i64 = (1i64 << 53) - 1;
const JS_MIN_SAFE_INTEGER: i64 = -JS_MAX_SAFE_INTEGER;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpHeaderError {
    #[error("invalid base64 payload in MCP header value")]
    InvalidBase64,
    #[error("MCP base64 header value is not valid UTF-8")]
    InvalidUtf8,
    #[error("x-mcp-header is only permitted on statically reachable properties")]
    NotStaticallyReachable,
    #[error("x-mcp-header must be a string")]
    NonStringAnnotation,
    #[error("invalid x-mcp-header token '{0}'")]
    InvalidHeaderToken(String),
    #[error("duplicate x-mcp-header '{0}'")]
    DuplicateHeaderName(String),
    #[error("x-mcp-header '{0}' requires primitive type string, integer, or boolean")]
    UnsupportedPropertyType(String),
    #[error("x-mcp-header parameter '{0}' must be a safe integer")]
    NonIntegerValue(String),
    #[error("x-mcp-header integer parameter '{0}' is outside JavaScript safe range")]
    UnsafeIntegerRange(String),
}

fn is_plain_mcp_header_value(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let bytes = value.as_bytes();
    if matches!(bytes.first(), Some(b' ' | b'\t')) || matches!(bytes.last(), Some(b' ' | b'\t')) {
        return false;
    }
    if value.starts_with(BASE64_SENTINEL_PREFIX) && value.ends_with(BASE64_SENTINEL_SUFFIX) {
        return false;
    }
    bytes
        .iter()
        .all(|&b| (0x21..=0x7E).contains(&b) || b == b' ' || b == b'\t')
}

pub fn encode_mcp_header_value(value: &str) -> String {
    if is_plain_mcp_header_value(value) {
        value.to_owned()
    } else {
        format!(
            "{BASE64_SENTINEL_PREFIX}{}{BASE64_SENTINEL_SUFFIX}",
            base64::engine::general_purpose::STANDARD.encode(value.as_bytes())
        )
    }
}

pub fn decode_mcp_header_value(header: &str) -> Result<String, McpHeaderError> {
    if let Some(encoded) = header
        .strip_prefix(BASE64_SENTINEL_PREFIX)
        .and_then(|rest| rest.strip_suffix(BASE64_SENTINEL_SUFFIX))
    {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| McpHeaderError::InvalidBase64)?;
        String::from_utf8(decoded).map_err(|_| McpHeaderError::InvalidUtf8)
    } else {
        Ok(header.to_owned())
    }
}

fn is_http_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_valid_x_mcp_header_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(is_http_token_char)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct McpHeaderBinding {
    header_name: String,
    path: Vec<String>,
}

fn collect_x_mcp_header_bindings_in_object(
    map: &Map<String, Value>,
    path: &mut Vec<String>,
    statically_reachable: bool,
    seen_lower: &mut RapidHashSet<String>,
    bindings: &mut Vec<McpHeaderBinding>,
) -> Result<(), McpHeaderError> {
    if let Some(raw_header) = map.get("x-mcp-header") {
        if !statically_reachable {
            return Err(McpHeaderError::NotStaticallyReachable);
        }
        let Some(name) = raw_header.as_str() else {
            return Err(McpHeaderError::NonStringAnnotation);
        };
        if !is_valid_x_mcp_header_name(name) {
            return Err(McpHeaderError::InvalidHeaderToken(name.to_owned()));
        }
        let lower = name.to_ascii_lowercase();
        if !seen_lower.insert(lower) {
            return Err(McpHeaderError::DuplicateHeaderName(name.to_owned()));
        }
        let is_primitive = matches!(
            map.get("type").and_then(Value::as_str),
            Some("string" | "integer" | "boolean")
        );
        if !is_primitive {
            return Err(McpHeaderError::UnsupportedPropertyType(name.to_owned()));
        }
        bindings.push(McpHeaderBinding {
            header_name: format!("{MCP_PARAM_HEADER_PREFIX}{name}"),
            path: path.clone(),
        });
    }
    for (key, child) in map {
        if key == "x-mcp-header" {
            continue;
        }
        if key == "properties" {
            if let Value::Object(props) = child {
                for (prop_name, prop_schema) in props {
                    path.push(prop_name.clone());
                    collect_x_mcp_header_bindings(
                        prop_schema,
                        path,
                        statically_reachable,
                        seen_lower,
                        bindings,
                    )?;
                    path.pop();
                }
            }
        } else {
            collect_x_mcp_header_bindings(child, path, false, seen_lower, bindings)?;
        }
    }
    Ok(())
}

fn collect_x_mcp_header_bindings(
    node: &Value,
    path: &mut Vec<String>,
    statically_reachable: bool,
    seen_lower: &mut RapidHashSet<String>,
    bindings: &mut Vec<McpHeaderBinding>,
) -> Result<(), McpHeaderError> {
    match node {
        Value::Object(map) => collect_x_mcp_header_bindings_in_object(
            map,
            path,
            statically_reachable,
            seen_lower,
            bindings,
        ),
        Value::Array(items) => {
            for item in items {
                collect_x_mcp_header_bindings(item, path, false, seen_lower, bindings)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn validate_tool_mcp_headers(input_schema: &Map<String, Value>) -> Result<(), McpHeaderError> {
    let mut path = Vec::new();
    let mut seen = RapidHashSet::default();
    let mut bindings = Vec::new();
    collect_x_mcp_header_bindings_in_object(input_schema, &mut path, true, &mut seen, &mut bindings)
}

pub fn extract_mcp_param_headers(
    input_schema: &Map<String, Value>,
    arguments: Option<&Map<String, Value>>,
) -> Result<Vec<(String, String)>, McpHeaderError> {
    let mut path = Vec::new();
    let mut seen = RapidHashSet::default();
    let mut bindings = Vec::new();
    collect_x_mcp_header_bindings_in_object(
        input_schema,
        &mut path,
        true,
        &mut seen,
        &mut bindings,
    )?;
    let Some(arguments) = arguments else {
        return Ok(Vec::new());
    };
    let mut headers = Vec::new();
    for binding in bindings {
        let Some((first, rest)) = binding.path.split_first() else {
            continue;
        };
        let mut cursor = arguments.get(first);
        for segment in rest {
            cursor = cursor.and_then(|value| value.as_object()?.get(segment));
        }
        let Some(value) = cursor else {
            continue;
        };
        let raw = match value {
            Value::Null => continue,
            Value::String(text) => text.clone(),
            Value::Bool(flag) => flag.to_string(),
            Value::Number(number) => {
                let Some(int_val) = number.as_i64() else {
                    return Err(McpHeaderError::NonIntegerValue(binding.path.join(".")));
                };
                if !(JS_MIN_SAFE_INTEGER..=JS_MAX_SAFE_INTEGER).contains(&int_val) {
                    return Err(McpHeaderError::UnsafeIntegerRange(binding.path.join(".")));
                }
                int_val.to_string()
            }
            _ => continue,
        };
        headers.push((binding.header_name, encode_mcp_header_value(&raw)));
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_header_value_encoding_matches_2026_spec_examples() {
        let cases = [
            ("us-west1", "us-west1"),
            ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
            (" padded ", "=?base64?IHBhZGRlZCA=?="),
            ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?="),
            ("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="),
        ];
        for (plain, encoded) in cases {
            assert_eq!(encode_mcp_header_value(plain), encoded);
            assert_eq!(decode_mcp_header_value(encoded).unwrap(), plain);
        }
        assert_eq!(
            decode_mcp_header_value("=?base64?!!!not-base64!!!?="),
            Err(McpHeaderError::InvalidBase64)
        );
    }

    #[test]
    fn x_mcp_header_validates_constraints_and_extracts_encoded_headers() {
        let valid_schema = serde_json::json!({
            "type": "object",
            "properties": {
                "region": { "type": "string", "x-mcp-header": "Region" },
                "nested": {
                    "type": "object",
                    "properties": {
                        "count": { "type": "integer", "x-mcp-header": "Count" },
                        "dry_run": { "type": "boolean", "x-mcp-header": "Dry-Run" }
                    }
                }
            }
        });
        let schema_map = valid_schema.as_object().unwrap();
        validate_tool_mcp_headers(schema_map).expect("valid schema");

        let args = serde_json::json!({
            "region": "Hello, 世界",
            "nested": { "count": 42, "dry_run": true }
        });
        let headers = extract_mcp_param_headers(schema_map, args.as_object()).unwrap();
        assert_eq!(
            headers,
            vec![
                ("mcp-param-Count".to_owned(), "42".to_owned()),
                ("mcp-param-Dry-Run".to_owned(), "true".to_owned()),
                (
                    "mcp-param-Region".to_owned(),
                    "=?base64?SGVsbG8sIOS4lueVjA==?=".to_owned()
                ),
            ]
        );

        let invalid_duplicate = serde_json::json!({
            "type": "object",
            "properties": {
                "a": { "type": "string", "x-mcp-header": "Region" },
                "b": { "type": "string", "x-mcp-header": "region" }
            }
        });
        assert_eq!(
            validate_tool_mcp_headers(invalid_duplicate.as_object().unwrap()),
            Err(McpHeaderError::DuplicateHeaderName("region".to_owned()))
        );

        let invalid_number = serde_json::json!({
            "type": "object",
            "properties": { "ratio": { "type": "number", "x-mcp-header": "Ratio" } }
        });
        assert_eq!(
            validate_tool_mcp_headers(invalid_number.as_object().unwrap()),
            Err(McpHeaderError::UnsupportedPropertyType("Ratio".to_owned()))
        );

        let invalid_array_item = serde_json::json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "items": { "type": "string", "x-mcp-header": "Item" }
                }
            }
        });
        assert_eq!(
            validate_tool_mcp_headers(invalid_array_item.as_object().unwrap()),
            Err(McpHeaderError::NotStaticallyReachable)
        );
    }
}
