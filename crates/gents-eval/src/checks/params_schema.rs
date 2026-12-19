use regex::Regex;
use serde_json::{Map, Number, Value};

pub(crate) fn validate(schema: &Value, instance: &Value) -> Vec<String> {
    let mut schema_errors = Vec::new();
    validate_schema_tree(schema, "", &mut schema_errors);
    if !schema_errors.is_empty() {
        return schema_errors;
    }
    let mut problems = Vec::new();
    validate_node(schema, instance, "", &mut problems);
    problems
}

fn validate_schema_tree(schema: &Value, path: &str, errors: &mut Vec<String>) {
    match schema {
        Value::Bool(_) => {}
        Value::Object(map) => validate_schema_object_shape(map, path, errors),
        _ => push_problem(errors, path, "schema must be an object or boolean"),
    }
}

fn validate_schema_object_shape(schema: &Map<String, Value>, path: &str, errors: &mut Vec<String>) {
    for key in schema.keys() {
        if !matches!(
            key.as_str(),
            "type"
                | "properties"
                | "required"
                | "additionalProperties"
                | "minProperties"
                | "items"
                | "minItems"
                | "minLength"
                | "minimum"
                | "const"
                | "pattern"
                | "oneOf"
                | "anyOf"
                | "not"
                | "description"
                | "default"
                | "title"
                | "$schema"
                | "$comment"
        ) {
            push_problem(errors, path, &format!("unsupported schema keyword {key:?}"));
        }
    }

    if let Some(expected_type) = schema.get("type") {
        let valid_type_name = |name: &str| {
            matches!(
                name,
                "object" | "array" | "string" | "integer" | "number" | "boolean" | "null"
            )
        };
        let valid = match expected_type {
            Value::String(name) => valid_type_name(name),
            Value::Array(names) => {
                !names.is_empty()
                    && names
                        .iter()
                        .all(|item| item.as_str().is_some_and(valid_type_name))
            }
            _ => false,
        };
        if !valid {
            push_problem(
                errors,
                path,
                &format!("invalid schema type declaration {expected_type}"),
            );
        }
    }

    if let Some(required) = schema.get("required") {
        if !required
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
        {
            push_problem(errors, path, "schema required must be an array of strings");
        }
    }

    for keyword in ["minProperties", "minItems", "minLength"] {
        if let Some(value) = schema.get(keyword) {
            if value.as_u64().is_none() {
                push_problem(
                    errors,
                    path,
                    &format!("schema {keyword} must be a non-negative integer"),
                );
            }
        }
    }

    if let Some(minimum) = schema.get("minimum") {
        if !minimum.is_number() {
            push_problem(errors, path, "schema minimum must be a number");
        }
    }

    if let Some(pattern) = schema.get("pattern") {
        match pattern.as_str() {
            Some(raw) => {
                if let Err(error) = Regex::new(&translate_ecma_pattern(raw)) {
                    push_problem(
                        errors,
                        path,
                        &format!("pattern {raw:?} failed to compile: {error}"),
                    );
                }
            }
            None => push_problem(errors, path, "schema pattern must be a string"),
        }
    }

    validate_schema_children(schema, path, errors);
}

fn validate_schema_children(schema: &Map<String, Value>, path: &str, errors: &mut Vec<String>) {
    if let Some(properties) = schema.get("properties") {
        match properties.as_object() {
            Some(map) => {
                for (key, subschema) in map {
                    validate_schema_tree(subschema, &child_path(path, key), errors);
                }
            }
            None => push_problem(errors, path, "schema properties must be an object"),
        }
    }

    if let Some(additional) = schema.get("additionalProperties") {
        validate_schema_tree(
            additional,
            &child_path(path, "additionalProperties"),
            errors,
        );
    }

    if let Some(items) = schema.get("items") {
        validate_schema_tree(items, &child_path(path, "items"), errors);
    }

    for keyword in ["oneOf", "anyOf"] {
        if let Some(branches) = schema.get(keyword) {
            match branches.as_array() {
                Some(list) if !list.is_empty() => {
                    for (index, branch) in list.iter().enumerate() {
                        validate_schema_tree(
                            branch,
                            &child_path(path, &format!("{keyword}[{index}]")),
                            errors,
                        );
                    }
                }
                _ => push_problem(
                    errors,
                    path,
                    &format!("schema {keyword} must be a non-empty array"),
                ),
            }
        }
    }

    if let Some(forbidden) = schema.get("not") {
        validate_schema_tree(forbidden, &child_path(path, "not"), errors);
    }
}

fn validate_node(schema: &Value, instance: &Value, path: &str, problems: &mut Vec<String>) {
    match schema {
        Value::Bool(true) => {}
        Value::Bool(false) => push_problem(problems, path, "value is disallowed by schema"),
        Value::Object(map) => validate_schema_object(map, instance, path, problems),
        _ => push_problem(problems, path, "schema must be an object or boolean"),
    }
}

fn validate_schema_object(
    schema: &Map<String, Value>,
    instance: &Value,
    path: &str,
    problems: &mut Vec<String>,
) {
    if let Some(expected_type) = schema.get("type") {
        if !matches_type(expected_type, instance) {
            push_problem(
                problems,
                path,
                &format!(
                    "expected type {expected_type}, got {}",
                    value_kind(instance)
                ),
            );
        }
    }

    if let Some(expected_const) = schema.get("const") {
        if !json_equal(instance, expected_const) {
            push_problem(
                problems,
                path,
                &format!("expected constant value {expected_const}"),
            );
        }
    }

    if let Some(object) = instance.as_object() {
        validate_object_keywords(schema, object, path, problems);
    }
    if let Some(array) = instance.as_array() {
        validate_array_keywords(schema, array, path, problems);
    }
    if let Some(text) = instance.as_str() {
        validate_string_keywords(schema, text, path, problems);
    }
    if let Some(number) = instance.as_number() {
        validate_number_keywords(schema, number, path, problems);
    }
    validate_combinators(schema, instance, path, problems);
}

fn validate_object_keywords(
    schema: &Map<String, Value>,
    object: &Map<String, Value>,
    path: &str,
    problems: &mut Vec<String>,
) {
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for field in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(field) {
                push_problem(
                    problems,
                    path,
                    &format!("required property {field:?} is missing"),
                );
            }
        }
    }

    if let Some(min_props) = schema.get("minProperties").and_then(Value::as_u64) {
        if (object.len() as u64) < min_props {
            push_problem(
                problems,
                path,
                &format!("object must have at least {min_props} properties"),
            );
        }
    }

    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(properties) = properties {
        for (key, subschema) in properties {
            if let Some(value) = object.get(key) {
                validate_node(subschema, value, &child_path(path, key), problems);
            }
        }
    }

    if let Some(additional) = schema.get("additionalProperties") {
        for (key, value) in object {
            if properties.is_some_and(|props| props.contains_key(key)) {
                continue;
            }
            match additional {
                Value::Bool(true) => {}
                Value::Bool(false) => {
                    push_problem(
                        problems,
                        &child_path(path, key),
                        "unknown property is not allowed",
                    );
                }
                subschema => validate_node(subschema, value, &child_path(path, key), problems),
            }
        }
    }
}

fn validate_array_keywords(
    schema: &Map<String, Value>,
    array: &[Value],
    path: &str,
    problems: &mut Vec<String>,
) {
    if let Some(min_items) = schema.get("minItems").and_then(Value::as_u64) {
        if (array.len() as u64) < min_items {
            push_problem(
                problems,
                path,
                &format!("array must contain at least {min_items} items"),
            );
        }
    }
    if let Some(item_schema) = schema.get("items") {
        for (index, item) in array.iter().enumerate() {
            let item_path = if path.is_empty() {
                format!("[{index}]")
            } else {
                format!("{path}[{index}]")
            };
            validate_node(item_schema, item, &item_path, problems);
        }
    }
}

fn validate_string_keywords(
    schema: &Map<String, Value>,
    text: &str,
    path: &str,
    problems: &mut Vec<String>,
) {
    if let Some(min_length) = schema.get("minLength").and_then(Value::as_u64) {
        if (text.chars().count() as u64) < min_length {
            push_problem(
                problems,
                path,
                &format!("string length must be at least {min_length}"),
            );
        }
    }
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
        let translated = translate_ecma_pattern(pattern);
        match Regex::new(&translated) {
            Ok(regex) => {
                if !regex.is_match(text) {
                    push_problem(
                        problems,
                        path,
                        &format!("string does not match pattern {pattern:?}"),
                    );
                }
            }
            Err(error) => {
                push_problem(
                    problems,
                    path,
                    &format!("pattern {pattern:?} failed to compile: {error}"),
                );
            }
        }
    }
}

fn validate_number_keywords(
    schema: &Map<String, Value>,
    number: &Number,
    path: &str,
    problems: &mut Vec<String>,
) {
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_number) {
        if !number_ge(number, minimum) {
            push_problem(problems, path, &format!("number must be >= {minimum}"));
        }
    }
}

fn validate_combinators(
    schema: &Map<String, Value>,
    instance: &Value,
    path: &str,
    problems: &mut Vec<String>,
) {
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        let matched = branches
            .iter()
            .filter(|branch| subschema_holds(branch, instance))
            .count();
        if matched != 1 {
            push_problem(
                problems,
                path,
                &format!("must match exactly one schema branch (matched {matched})"),
            );
        }
    }
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        if !branches
            .iter()
            .any(|branch| subschema_holds(branch, instance))
        {
            push_problem(problems, path, "must match at least one schema branch");
        }
    }
    if let Some(forbidden) = schema.get("not") {
        if subschema_holds(forbidden, instance) {
            push_problem(problems, path, "must not match forbidden schema");
        }
    }
}

fn subschema_holds(schema: &Value, instance: &Value) -> bool {
    let mut nested = Vec::new();
    validate_node(schema, instance, "", &mut nested);
    nested.is_empty()
}

fn matches_type(expected: &Value, instance: &Value) -> bool {
    match expected {
        Value::String(name) => matches_single_type(name, instance),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| matches_single_type(name, instance)),
        _ => false,
    }
}

fn matches_single_type(name: &str, instance: &Value) -> bool {
    match name {
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "boolean" => instance.is_boolean(),
        "null" => instance.is_null(),
        "number" => instance.is_number(),
        "integer" => instance.as_number().is_some_and(is_json_integer),
        _ => false,
    }
}

fn is_json_integer(number: &Number) -> bool {
    number.is_i64()
        || number.is_u64()
        || number
            .as_f64()
            .is_some_and(|value| value.is_finite() && value.fract() == 0.0)
}

fn number_ge(value: &Number, minimum: &Number) -> bool {
    if let (Some(a), Some(b)) = (value.as_i64(), minimum.as_i64()) {
        return a >= b;
    }
    if let (Some(a), Some(b)) = (value.as_u64(), minimum.as_u64()) {
        return a >= b;
    }
    if let (Some(a), Some(b)) = (value.as_i64(), minimum.as_u64()) {
        return a >= 0 && (a as u64) >= b;
    }
    if let (Some(a), Some(b)) = (value.as_u64(), minimum.as_i64()) {
        return b < 0 || a >= (b as u64);
    }
    match (value.as_f64(), minimum.as_f64()) {
        (Some(a), Some(b)) => a >= b,
        _ => false,
    }
}

fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => number_ge(a, b) && number_ge(b, a),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| json_equal(value, other)))
        }
        _ => left == right,
    }
}

/// External premise: `jsonschema` 0.46.5 translates ECMA-262 Perl shorthands
/// (`\s`, `\S`, `\d`, `\D`, `\w`, `\W`) to ASCII/ECMA character classes rather
/// than Rust `regex`'s Unicode defaults.
fn translate_ecma_pattern(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    let mut in_class = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('d') => out.push_str(if in_class { "0-9" } else { "[0-9]" }),
                Some('D') => out.push_str(if in_class { "\\D" } else { "[^0-9]" }),
                Some('w') => out.push_str(if in_class {
                    "A-Za-z0-9_"
                } else {
                    "[A-Za-z0-9_]"
                }),
                Some('W') => out.push_str(if in_class { "\\W" } else { "[^A-Za-z0-9_]" }),
                Some('s') => out.push_str(if in_class {
                    " \t\n\r\u{000b}\u{000c}\u{00a0}\u{feff}\u{2003}\u{2029}"
                } else {
                    "[ \t\n\r\u{000b}\u{000c}\u{00a0}\u{feff}\u{2003}\u{2029}]"
                }),
                Some('S') => out.push_str(if in_class {
                    "\\S"
                } else {
                    "[^ \t\n\r\u{000b}\u{000c}\u{00a0}\u{feff}\u{2003}\u{2029}]"
                }),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            '[' => {
                in_class = true;
                out.push(ch);
            }
            ']' => {
                in_class = false;
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn child_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn push_problem(problems: &mut Vec<String>, path: &str, message: &str) {
    if path.is_empty() {
        problems.push(message.to_owned());
    } else {
        problems.push(format!("{path}: {message}"));
    }
}
