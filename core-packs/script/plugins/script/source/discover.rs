use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::{HostError, CANCELLED, UNKNOWN_TOOL_HINT};

pub const DEFAULT_SEARCH_LIMIT: usize = 8;
const MAX_SEARCH_LIMIT: usize = 100;
const SUMMARY_MAX_CHARS: usize = 120;
const MAX_SIGNATURE_DEPTH: usize = 3;
const MAX_NESTED_PROPS: usize = 6;
const MAX_ENUM_ITEMS: usize = 6;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoverError {
    Stopped,
    Protocol(String),
    Failed(String),
}

impl DiscoverError {
    pub fn into_message(self) -> String {
        match self {
            Self::Stopped => CANCELLED.to_owned(),
            Self::Protocol(message) | Self::Failed(message) => message,
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    names: Option<Vec<String>>,
    defs: BTreeMap<String, ToolDef>,
    full: bool,
}

impl Catalog {
    pub fn cached_names(&self) -> Option<&[String]> {
        self.names.as_deref()
    }

    pub fn cached_def(&self, name: &str) -> Option<&ToolDef> {
        self.defs.get(name)
    }

    pub fn names<F>(&mut self, host: &F) -> Result<Vec<String>, DiscoverError>
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        if let Some(names) = &self.names {
            return Ok(names.clone());
        }
        let answer = ask_json(host, &json!({"describe": Value::Null}))?;
        let Some(items) = answer.get("result").and_then(Value::as_array) else {
            return Err(DiscoverError::Protocol(protocol_message(
                "describe returned no tool surface",
                &answer,
            )));
        };
        let mut names = Vec::with_capacity(items.len());
        for item in items {
            let Some(name) = item.as_str() else {
                return Err(DiscoverError::Protocol(protocol_message(
                    "describe returned no tool surface",
                    &answer,
                )));
            };
            names.push(name.to_owned());
        }
        self.names = Some(names.clone());
        Ok(names)
    }

    pub fn describe_one<F>(&mut self, name: &str, host: &F) -> Result<ToolDef, DiscoverError>
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        if let Some(def) = self.defs.get(name) {
            return Ok(def.clone());
        }
        if self.full {
            return Err(DiscoverError::Failed(self.unknown_tool_error(name, host)));
        }
        let answer = ask_json(host, &json!({"describe": name}))?;
        if let Some(error) = answer.get("error").and_then(Value::as_str) {
            if error.starts_with("expected ") {
                return Err(DiscoverError::Protocol(protocol_message(
                    "describe returned no tool surface",
                    &answer,
                )));
            }
            if error.contains("not in this request's granted tool surface") {
                return Err(DiscoverError::Failed(self.unknown_tool_error(name, host)));
            }
            return Err(DiscoverError::Failed(error.to_owned()));
        }
        let Some(result) = answer.get("result") else {
            return Err(DiscoverError::Protocol(protocol_message(
                "describe returned no tool surface",
                &answer,
            )));
        };
        let Some(def) = parse_tool_def(Some(name), result) else {
            return Err(DiscoverError::Protocol(protocol_message(
                "describe returned no tool surface",
                &answer,
            )));
        };
        self.defs.insert(name.to_owned(), def.clone());
        Ok(def)
    }

    pub fn unknown_tool_error<F>(&mut self, name: &str, host: &F) -> String
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        let available = self.names(host).unwrap_or_default();
        let suggestions = suggest_closest(name, &available, 3);
        let best_def = suggestions
            .first()
            .and_then(|best| self.describe_one(best, host).ok());
        format_unknown_tool_message(name, &suggestions, best_def.as_ref())
    }

    pub fn unknown_call_hint_with_host<F>(
        &mut self,
        missing_tool: Option<&str>,
        missing_member: Option<(&str, &str)>,
        host: &F,
    ) -> String
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        if let Some((tool_name, prop)) = missing_member {
            if let Ok(def) = self.describe_one(tool_name, host) {
                let sig = render_signature(&def.name, &def.parameters);
                let ex = render_example(&def.name, &def.description, &def.parameters);
                let tool_ref = format_tool_ref(tool_name);
                return format!(
                    "{tool_ref} has no method '{prop}' ({tool_name} is a flat tool, not a chained command tool). Expected: {sig}. Example: {ex}."
                );
            }
        }
        let Some(name) = missing_tool else {
            return UNKNOWN_TOOL_HINT.to_owned();
        };
        let available = self
            .cached_names()
            .map(<[String]>::to_vec)
            .unwrap_or_default();
        let suggestions = suggest_closest(name, &available, 3);
        let best_def = suggestions
            .first()
            .and_then(|best| self.describe_one(best, host).ok());
        format_unknown_call_hint(name, &suggestions, best_def.as_ref())
    }

    pub fn load_all<F>(&mut self, host: &F) -> Result<Vec<ToolDef>, DiscoverError>
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        if self.full {
            return Ok(self.defs.values().cloned().collect());
        }
        let answer = ask_json(host, &json!({"describe_all": true}))?;
        if let Some(items) = answer.get("result").and_then(Value::as_array) {
            let mut defs = BTreeMap::new();
            for item in items {
                let Some(def) = parse_tool_def(None, item) else {
                    return Err(DiscoverError::Protocol(protocol_message(
                        "describe_all returned malformed tool definition",
                        &answer,
                    )));
                };
                defs.insert(def.name.clone(), def);
            }
            let names: Vec<String> = defs.keys().cloned().collect();
            let list: Vec<ToolDef> = defs.values().cloned().collect();
            self.defs = defs;
            self.names = Some(names);
            self.full = true;
            return Ok(list);
        }
        if let Some(error) = answer.get("error").and_then(Value::as_str) {
            if error.starts_with("expected ") || error.contains("exceeds ") {
                return self.load_all_fallback(host);
            }
            return Err(DiscoverError::Failed(error.to_owned()));
        }
        Err(DiscoverError::Protocol(protocol_message(
            "describe_all returned no tool catalog",
            &answer,
        )))
    }

    fn load_all_fallback<F>(&mut self, host: &F) -> Result<Vec<ToolDef>, DiscoverError>
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        let names = self.names(host)?;
        for name in &names {
            let _ = self.describe_one(name, host)?;
        }
        let sorted_names: Vec<String> = self.defs.keys().cloned().collect();
        self.names = Some(sorted_names);
        self.full = true;
        Ok(self.defs.values().cloned().collect())
    }

    pub fn list_tools<F>(&mut self, filter: Option<&str>, host: &F) -> Result<Value, DiscoverError>
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        let defs = self.load_all(host)?;
        Ok(list_tools_from_defs(&defs, filter))
    }

    pub fn search_tools<F>(
        &mut self,
        query: &str,
        limit: usize,
        host: &F,
    ) -> Result<Value, DiscoverError>
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        let defs = self.load_all(host)?;
        Ok(search_tools_from_defs(&defs, query, limit))
    }

    pub fn describe_tool<F>(&mut self, name: &str, host: &F) -> Result<Value, DiscoverError>
    where
        F: Fn(String) -> Result<String, HostError>,
    {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DiscoverError::Failed(
                "describeTool requires a non-empty tool name".to_owned(),
            ));
        }
        match self.describe_one(trimmed, host) {
            Ok(def) => Ok(describe_tool_value(&def)),
            Err(err @ DiscoverError::Failed(_)) => {
                let (stripped, had_prefix) = match trimmed.strip_prefix("tools.") {
                    Some(rest) => (rest.trim(), true),
                    None => (trimmed, false),
                };
                let stripped = stripped
                    .strip_suffix("()")
                    .unwrap_or(stripped)
                    .trim()
                    .trim_end_matches('.')
                    .trim();
                if stripped.is_empty() {
                    return Err(err);
                }

                let words: Vec<&str> = stripped.split_whitespace().collect();
                if words.len() == 1 && !words[0].contains('.') {
                    if had_prefix || stripped != trimmed {
                        match self.describe_one(words[0], host) {
                            Ok(def) => return Ok(describe_tool_value(&def)),
                            Err(stop @ (DiscoverError::Stopped | DiscoverError::Protocol(_))) => {
                                return Err(stop);
                            }
                            Err(_) => {}
                        }
                    }
                    return Err(err);
                }

                let mut candidates: Vec<(&str, Vec<&str>)> = Vec::new();
                if words.len() >= 2 {
                    candidates.push((words[0], words[1..].to_vec()));
                }
                if words[0].contains('.') {
                    let dot_parts: Vec<&str> =
                        words[0].split('.').filter(|seg| !seg.is_empty()).collect();
                    if dot_parts.len() >= 2 {
                        let mut rest = dot_parts[1..].to_vec();
                        rest.extend(words[1..].iter().copied());
                        candidates.push((dot_parts[0], rest));
                    }
                }

                for (root, rest) in candidates {
                    match self.describe_one(root, host) {
                        Ok(def) if is_command_schema(&def.parameters) => {
                            let mut value = describe_tool_value(&def);
                            let note = command_subcommand_note(&def.name, &rest);
                            if let Some(obj) = value.as_object_mut() {
                                obj.insert("note".to_owned(), Value::String(note));
                            }
                            return Ok(value);
                        }
                        Err(stop @ (DiscoverError::Stopped | DiscoverError::Protocol(_))) => {
                            return Err(stop);
                        }
                        _ => {}
                    }
                }
                Err(err)
            }
            Err(other) => Err(other),
        }
    }
}

pub(crate) const RESERVED_PROXY_PROPS: &[&str] = &[
    "name",
    "description",
    "parameters",
    "signature",
    "example",
    "then",
    "toJSON",
    "toString",
    "valueOf",
    "toLocaleString",
    "constructor",
    "prototype",
    "__proto__",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
];

fn is_reserved_proxy_prop(name: &str) -> bool {
    RESERVED_PROXY_PROPS.contains(&name)
}

fn command_subcommand_note(tool_name: &str, rest: &[&str]) -> String {
    let mut topic: Vec<&str> = rest.to_vec();
    while topic.first().copied() == Some("help") {
        topic.remove(0);
    }
    while topic.last().copied() == Some("help") {
        topic.pop();
    }
    let tool_ref = format_tool_ref(tool_name);
    match topic.as_slice() {
        [] => format!(
            "{tool_name} is a single command tool; for subcommand help run script: return await {tool_ref}.help();"
        ),
        [single] if !is_reserved_proxy_prop(single) => {
            let quoted = serde_json::to_string(single).unwrap_or_else(|_| format!("\"{single}\""));
            let chained = format_chained_call(tool_name, &[single, "help"]);
            format!(
                "{tool_name} is a single command tool; for subcommand help run script: return await {tool_ref}.help({quoted}); (or {chained};)"
            )
        }
        many => {
            let args: Vec<String> = many
                .iter()
                .map(|s| serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")))
                .collect();
            format!(
                "{tool_name} is a single command tool; for subcommand help run script: return await {tool_ref}.help({});",
                args.join(", ")
            )
        }
    }
}

pub fn answer<F>(query: &str, enabled: bool, host: &F) -> Result<Value, String>
where
    F: Fn(String) -> Result<String, HostError>,
{
    if !enabled {
        return Err(
            "tool discovery requires tool access; enable tools or omit with_tools: false"
                .to_owned(),
        );
    }
    let trimmed = query.trim();
    let mut catalog = Catalog::default();
    let result = if trimmed == "list" {
        catalog.list_tools(None, host)
    } else if let Some(filter) = trimmed.strip_prefix("list ") {
        let filter = filter.trim();
        let filter = (!filter.is_empty()).then_some(filter);
        catalog.list_tools(filter, host)
    } else if trimmed == "search" {
        return Err(r#"discover "search <query>" requires a non-empty query"#.to_owned());
    } else if let Some(search) = trimmed.strip_prefix("search ") {
        let search = search.trim();
        if search.is_empty() {
            return Err(r#"discover "search <query>" requires a non-empty query"#.to_owned());
        }
        catalog.search_tools(search, DEFAULT_SEARCH_LIMIT, host)
    } else if trimmed == "describe" {
        return Err(r#"discover "describe <name>" requires a tool name"#.to_owned());
    } else if let Some(name) = trimmed.strip_prefix("describe ") {
        let name = name.trim();
        if name.is_empty() {
            return Err(r#"discover "describe <name>" requires a tool name"#.to_owned());
        }
        catalog.describe_tool(name, host)
    } else {
        return Err(
            r#"discover expects "list", "list <filter>", "search <query>", or "describe <name>""#
                .to_owned(),
        );
    };
    result.map_err(DiscoverError::into_message)
}

fn ask_json<F>(host: &F, request: &Value) -> Result<Value, DiscoverError>
where
    F: Fn(String) -> Result<String, HostError>,
{
    let raw = host(request.to_string()).map_err(|error| match error {
        HostError::Stopped => DiscoverError::Stopped,
        HostError::Failed(message) => DiscoverError::Failed(message),
    })?;
    serde_json::from_str(&raw).map_err(|error| {
        DiscoverError::Protocol(format!(
            "ScriptHostProtocolMismatch: invalid JSON from host: {error}"
        ))
    })
}

fn protocol_message(operation: &str, answer: &Value) -> String {
    format!(
        "ScriptHostProtocolMismatch: {operation}: {answer}. Update the host or install the script pack version matching it."
    )
}

fn parse_tool_def(fallback_name: Option<&str>, value: &Value) -> Option<ToolDef> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .or(fallback_name)?
        .to_owned();
    let description = value.get("description")?.as_str()?.to_owned();
    let parameters = value.get("parameters")?;
    if !parameters.is_object() {
        return None;
    }
    Some(ToolDef {
        name,
        description,
        parameters: parameters.clone(),
    })
}

pub fn is_command_schema(parameters: &Value) -> bool {
    let Some(argv) = parameters.pointer("/properties/argv") else {
        return false;
    };
    match argv.get("type") {
        Some(Value::String(kind)) => kind == "array",
        Some(Value::Array(kinds)) => kinds.iter().any(|k| k.as_str() == Some("array")),
        _ => false,
    }
}

pub fn declared_subcommands(parameters: &Value) -> Vec<String> {
    let enum_items = parameters
        .pointer("/properties/argv/prefixItems/0/enum")
        .or_else(|| parameters.pointer("/properties/argv/items/enum"))
        .and_then(Value::as_array);
    let Some(items) = enum_items else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn extract_summary(description: &str) -> String {
    let first_line = description
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let normalized = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let sentence = first_sentence(&normalized);
    truncate_chars(sentence, SUMMARY_MAX_CHARS)
}

fn first_sentence(text: &str) -> &str {
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(b, b'.' | b'?' | b'!') && idx + 1 < bytes.len() && bytes[idx + 1] == b' ' {
            if b == b'.' && is_abbreviation(&text[..=idx]) {
                continue;
            }
            return &text[..=idx];
        }
    }
    text
}

fn is_abbreviation(prefix: &str) -> bool {
    let lower = prefix.to_ascii_lowercase();
    lower.ends_with("e.g.") || lower.ends_with("i.e.") || lower.ends_with("etc.")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let budget = max_chars.saturating_sub(3);
    let cut: String = text.chars().take(budget).collect();
    let trimmed = match cut.rfind(' ') {
        Some(pos) if pos >= budget / 2 => &cut[..pos],
        _ => cut.as_str(),
    };
    format!(
        "{}...",
        trimmed.trim_end_matches(|c: char| c.is_whitespace() || c == ',' || c == ';')
    )
}

pub fn render_signature(name: &str, parameters: &Value) -> String {
    let props = parameters.get("properties").and_then(Value::as_object);
    let required = required_set(parameters);
    let base = match props {
        Some(map) if !map.is_empty() => {
            let mut ordered: Vec<(&String, &Value, bool)> = map
                .iter()
                .map(|(key, schema)| (key, schema, required.contains(key.as_str())))
                .collect();
            ordered.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
            let fields: Vec<String> = ordered
                .into_iter()
                .map(|(key, schema, is_required)| {
                    let key_repr = format_ts_key(key);
                    let opt = if is_required { "" } else { "?" };
                    let ty = render_type(schema, 0);
                    format!("{key_repr}{opt}: {ty}")
                })
                .collect();
            format!("{name}(args: {{ {} }})", fields.join("; "))
        }
        _ => format!("{name}(args?: Record<string, unknown>)"),
    };
    if is_command_schema(parameters) {
        let tool_ref = format_tool_ref(name);
        format!("{base} /* also {tool_ref}.<cmd>(...args, options?) */")
    } else {
        base
    }
}

fn format_tool_ref(name: &str) -> String {
    if is_valid_js_ident(name) {
        format!("tools.{name}")
    } else {
        let quoted = serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""));
        format!("tools[{quoted}]")
    }
}

pub fn render_example(name: &str, description: &str, parameters: &Value) -> String {
    if is_command_schema(parameters) {
        let subcommands = declared_subcommands(parameters);
        if let Some(first) = subcommands.first() {
            return format_chained_call(name, &[first.as_str()]);
        }
        if let Some(segments) = extract_argv_example(description) {
            let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
            return format_chained_call(name, &refs);
        }
        return format_chained_call(name, &["help"]);
    }

    let tool_ref = format_tool_ref(name);
    let props = parameters.get("properties").and_then(Value::as_object);
    let Some(map) = props else {
        return format!("await {tool_ref}({{}})");
    };
    if map.is_empty() {
        return format!("await {tool_ref}({{}})");
    }
    let required = required_set(parameters);
    let mut chosen: Vec<(&String, &Value)> = if !required.is_empty() {
        map.iter()
            .filter(|(key, _)| required.contains(key.as_str()))
            .collect()
    } else {
        map.iter().take(2).collect()
    };
    chosen.sort_by(|a, b| a.0.cmp(b.0));
    if chosen.is_empty() {
        return format!("await {tool_ref}({{}})");
    }
    let pairs: Vec<String> = chosen
        .into_iter()
        .map(|(key, schema)| format!("{}: {}", format_ts_key(key), sample_value(schema)))
        .collect();
    format!("await {tool_ref}({{ {} }})", pairs.join(", "))
}

fn format_chained_call(tool_name: &str, segments: &[&str]) -> String {
    let mut out = format!("await {}", format_tool_ref(tool_name));
    for segment in segments {
        if is_valid_js_ident(segment) {
            out.push('.');
            out.push_str(segment);
        } else {
            out.push('[');
            out.push_str(
                &serde_json::to_string(segment).unwrap_or_else(|_| format!("\"{segment}\"")),
            );
            out.push(']');
        }
    }
    out.push_str("()");
    out
}

fn extract_argv_example(description: &str) -> Option<Vec<String>> {
    let mut fallback_help: Option<Vec<String>> = None;
    let bytes = description.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_end) = description[i..].find(']') {
                let slice = &description[i..=i + rel_end];
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(slice) {
                    let strings: Option<Vec<String>> = items
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    if let Some(words) = strings {
                        let concrete = !words.is_empty()
                            && words.len() <= 3
                            && words.iter().all(|w| is_concrete_segment(w));
                        if concrete {
                            if words.first().map(String::as_str) != Some("help") {
                                return Some(words);
                            }
                            if fallback_help.is_none() {
                                fallback_help = Some(words);
                            }
                        }
                    }
                }
                i += rel_end + 1;
                continue;
            }
        }
        i += 1;
    }
    fallback_help
}

fn is_concrete_segment(word: &str) -> bool {
    !word.is_empty()
        && !word.contains('<')
        && !word.contains('>')
        && !word.contains('.')
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && word.chars().any(|c| c.is_ascii_lowercase())
}

fn sample_value(schema: &Value) -> String {
    sample_value_depth(schema, 0)
}

fn sample_value_depth(schema: &Value, depth: usize) -> String {
    if let Some(constant) = schema.get("const") {
        return constant.to_string();
    }
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    {
        return first.to_string();
    }
    if let Some(default) = schema.get("default") {
        if !default.is_null() {
            return default.to_string();
        }
    }
    let kind = match schema.get("type") {
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|k| *k != "null"),
        _ => None,
    };
    if kind.is_none() && depth < MAX_SIGNATURE_DEPTH {
        for union_key in ["anyOf", "oneOf"] {
            if let Some(branches) = schema.get(union_key).and_then(Value::as_array) {
                if let Some(branch) = branches
                    .iter()
                    .find(|b| b.get("type").and_then(Value::as_str) != Some("null"))
                {
                    return sample_value_depth(branch, depth + 1);
                }
            }
        }
    }
    match kind {
        Some("string") => "\"...\"".to_owned(),
        Some("integer" | "number") => schema
            .get("minimum")
            .and_then(Value::as_i64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "1".to_owned()),
        Some("boolean") => "true".to_owned(),
        Some("array") => "[]".to_owned(),
        Some("object") => "{}".to_owned(),
        _ => "\"...\"".to_owned(),
    }
}

fn required_set(schema: &Value) -> BTreeSet<&str> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn is_valid_js_ident(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' || first == '$' => {
            chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        }
        _ => false,
    }
}

fn format_ts_key(key: &str) -> String {
    if is_valid_js_ident(key) {
        key.to_owned()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| format!("\"{key}\""))
    }
}

fn render_type(schema: &Value, depth: usize) -> String {
    if depth >= MAX_SIGNATURE_DEPTH {
        return "unknown".to_owned();
    }
    if let Some(constant) = schema.get("const") {
        return constant.to_string();
    }
    if let Some(variants) = schema.get("enum").and_then(Value::as_array) {
        if !variants.is_empty() {
            let mut parts: Vec<String> = variants
                .iter()
                .take(MAX_ENUM_ITEMS)
                .map(Value::to_string)
                .collect();
            if variants.len() > MAX_ENUM_ITEMS {
                parts.push("...".to_owned());
            }
            return parts.join(" | ");
        }
    }
    for union_key in ["oneOf", "anyOf"] {
        if let Some(branches) = schema.get(union_key).and_then(Value::as_array) {
            if !branches.is_empty() {
                let mut seen = BTreeSet::new();
                let mut parts = Vec::new();
                for branch in branches.iter().take(MAX_ENUM_ITEMS) {
                    let rendered = render_type(branch, depth + 1);
                    if seen.insert(rendered.clone()) {
                        parts.push(rendered);
                    }
                }
                if !parts.is_empty() {
                    return parts.join(" | ");
                }
            }
        }
    }
    match schema.get("type") {
        Some(Value::String(kind)) => render_scalar_type(kind, schema, depth),
        Some(Value::Array(kinds)) => {
            let mut seen = BTreeSet::new();
            let mut parts = Vec::new();
            for kind in kinds {
                if let Some(kind) = kind.as_str() {
                    let rendered = render_scalar_type(kind, schema, depth);
                    if seen.insert(rendered.clone()) {
                        parts.push(rendered);
                    }
                }
            }
            if parts.is_empty() {
                "unknown".to_owned()
            } else {
                parts.join(" | ")
            }
        }
        _ => {
            if schema
                .get("properties")
                .and_then(Value::as_object)
                .is_some()
            {
                render_object_type(schema, depth)
            } else {
                "unknown".to_owned()
            }
        }
    }
}

fn render_scalar_type(kind: &str, schema: &Value, depth: usize) -> String {
    match kind {
        "string" => "string".to_owned(),
        "integer" | "number" => "number".to_owned(),
        "boolean" => "boolean".to_owned(),
        "null" => "null".to_owned(),
        "array" => match schema.get("items") {
            Some(items) if items.is_object() => {
                let inner = render_type(items, depth + 1);
                if inner.contains(" | ") {
                    format!("({inner})[]")
                } else {
                    format!("{inner}[]")
                }
            }
            _ => "unknown[]".to_owned(),
        },
        "object" => render_object_type(schema, depth),
        _ => "unknown".to_owned(),
    }
}

fn render_object_type(schema: &Value, depth: usize) -> String {
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        if !props.is_empty() {
            if depth + 1 >= MAX_SIGNATURE_DEPTH {
                return "Record<string, unknown>".to_owned();
            }
            let required = required_set(schema);
            let mut ordered: Vec<(&String, &Value, bool)> = props
                .iter()
                .map(|(key, sub)| (key, sub, required.contains(key.as_str())))
                .collect();
            ordered.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
            let mut fields: Vec<String> = ordered
                .into_iter()
                .take(MAX_NESTED_PROPS)
                .map(|(key, sub, is_required)| {
                    let opt = if is_required { "" } else { "?" };
                    format!(
                        "{}{opt}: {}",
                        format_ts_key(key),
                        render_type(sub, depth + 1)
                    )
                })
                .collect();
            if props.len() > MAX_NESTED_PROPS {
                fields.push("...".to_owned());
            }
            return format!("{{ {} }}", fields.join("; "));
        }
    }
    if let Some(additional) = schema.get("additionalProperties") {
        if additional.is_object() {
            return format!("Record<string, {}>", render_type(additional, depth + 1));
        }
    }
    "Record<string, unknown>".to_owned()
}

pub fn describe_tool_value(def: &ToolDef) -> Value {
    json!({
        "name": def.name,
        "summary": extract_summary(&def.description),
        "signature": render_signature(&def.name, &def.parameters),
        "example": render_example(&def.name, &def.description, &def.parameters),
        "description": def.description,
        "parameters": def.parameters,
        "command": is_command_schema(&def.parameters),
    })
}

pub fn describe_one_payload(def: &ToolDef) -> Value {
    let mut value = describe_tool_value(def);
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "subcommands".to_owned(),
            Value::from(declared_subcommands(&def.parameters)),
        );
    }
    value
}

pub fn list_tools_from_defs(defs: &[ToolDef], filter: Option<&str>) -> Value {
    let filter_lower = filter.map(|s| s.trim().to_ascii_lowercase());
    let filter_tokens = filter_lower.as_deref().map(tokenize).unwrap_or_default();
    let items: Vec<Value> = defs
        .iter()
        .filter(|def| match filter_lower.as_deref() {
            None | Some("") => true,
            Some(needle) => {
                let name_lower = def.name.to_ascii_lowercase();
                let desc_lower = def.description.to_ascii_lowercase();
                if name_lower.contains(needle) || desc_lower.contains(needle) {
                    return true;
                }
                !filter_tokens.is_empty()
                    && filter_tokens
                        .iter()
                        .all(|token| name_lower.contains(token) || desc_lower.contains(token))
            }
        })
        .map(|def| {
            json!({
                "name": def.name,
                "summary": extract_summary(&def.description),
                "command": is_command_schema(&def.parameters),
            })
        })
        .collect();
    Value::Array(items)
}

pub fn search_tools_from_defs(defs: &[ToolDef], query: &str, limit: usize) -> Value {
    let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
    let query_lower = query.trim().to_ascii_lowercase();
    let query_tokens = tokenize(&query_lower);
    if query_tokens.is_empty() {
        let items: Vec<Value> = defs
            .iter()
            .take(limit)
            .map(|def| {
                json!({
                    "name": def.name,
                    "summary": extract_summary(&def.description),
                    "signature": render_signature(&def.name, &def.parameters),
                    "score": 0,
                })
            })
            .collect();
        return Value::Array(items);
    }

    let mut scored: Vec<(u32, &ToolDef)> = defs
        .iter()
        .filter_map(|def| {
            let score = score_tool(def, &query_lower, &query_tokens);
            (score > 0).then_some((score, def))
        })
        .collect();

    scored.sort_by(|(score_a, a), (score_b, b)| {
        score_b.cmp(score_a).then_with(|| a.name.cmp(&b.name))
    });
    scored.truncate(limit);

    Value::Array(
        scored
            .into_iter()
            .map(|(score, def)| {
                json!({
                    "name": def.name,
                    "summary": extract_summary(&def.description),
                    "signature": render_signature(&def.name, &def.parameters),
                    "score": score,
                })
            })
            .collect(),
    )
}

fn score_tool(def: &ToolDef, query_lower: &str, query_tokens: &[String]) -> u32 {
    let name_lower = def.name.to_ascii_lowercase();
    let desc_lower = def.description.to_ascii_lowercase();
    let name_tokens = tokenize(&def.name);
    let desc_tokens = tokenize(&def.description);
    let param_names = collect_param_names(&def.parameters);
    let param_tokens: Vec<String> = param_names.iter().flat_map(|p| tokenize(p)).collect();

    let mut score = 0u32;
    if name_lower == query_lower {
        score += 100;
    } else if name_lower.contains(query_lower) {
        score += 50;
    }

    let mut matched_tokens = 0usize;
    for token in query_tokens {
        let mut token_hit = false;
        if name_tokens.iter().any(|nt| nt == token) {
            score += 25;
            token_hit = true;
        } else if name_tokens.iter().any(|nt| nt.starts_with(token)) || name_lower.contains(token) {
            score += 15;
            token_hit = true;
        }
        if param_names.iter().any(|p| p == token) || param_tokens.iter().any(|pt| pt == token) {
            score += 12;
            token_hit = true;
        } else if param_names.iter().any(|p| p.contains(token)) {
            score += 8;
            token_hit = true;
        }
        if desc_tokens.iter().any(|dt| dt == token) {
            score += 6;
            token_hit = true;
        } else if desc_lower.contains(token) {
            score += 3;
            token_hit = true;
        }
        if token_hit {
            matched_tokens += 1;
        }
    }

    if query_tokens.len() > 1 && matched_tokens == query_tokens.len() {
        score += 15;
    }
    score
}

fn collect_param_names(parameters: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(props) = parameters.get("properties").and_then(Value::as_object) {
        for (key, sub) in props {
            out.push(key.to_ascii_lowercase());
            if let Some(nested) = sub.get("properties").and_then(Value::as_object) {
                for nested_key in nested.keys() {
                    out.push(nested_key.to_ascii_lowercase());
                }
            }
        }
    }
    out
}

pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;
    for ch in text.chars() {
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        prev_lower = ch.is_lowercase();
        for lower in ch.to_lowercase() {
            current.push(lower);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

pub fn suggest_closest(missing: &str, available: &[String], max_results: usize) -> Vec<String> {
    let needle = missing.trim().to_ascii_lowercase();
    if needle.is_empty() || available.is_empty() || max_results == 0 {
        return Vec::new();
    }
    let needle_tokens: BTreeSet<String> = tokenize(&needle).into_iter().collect();
    let max_dist = (needle.chars().count().max(3) / 2).clamp(1, 3);
    let mut ranked: Vec<(u8, usize, &str)> = Vec::new();
    for candidate in available {
        let cand_lower = candidate.to_ascii_lowercase();
        let dist = levenshtein(&needle, &cand_lower);
        let substring = cand_lower.contains(&needle) || needle.contains(&cand_lower);
        let shared_token = !needle_tokens.is_empty()
            && tokenize(&cand_lower)
                .into_iter()
                .any(|token| needle_tokens.contains(&token));
        if dist <= max_dist || substring || shared_token {
            let tier = if dist <= 1 {
                0
            } else if substring || shared_token {
                1
            } else {
                2
            };
            ranked.push((tier, dist, candidate.as_str()));
        }
    }
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(b.2))
    });
    ranked
        .into_iter()
        .take(max_results)
        .map(|(_, _, name)| name.to_owned())
        .collect()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn format_unknown_tool_message(
    name: &str,
    suggestions: &[String],
    best: Option<&ToolDef>,
) -> String {
    if suggestions.is_empty() {
        return format!(
            "tool '{name}' is not on this request's tool surface; use listTools() or searchTools(query) to discover granted tools."
        );
    }
    match best {
        Some(def) => format!(
            "tool '{name}' is not on this request's tool surface; did you mean: {}? Signature: {} | Example: {}. Use listTools() or searchTools(query) to discover granted tools.",
            suggestions.join(", "),
            render_signature(&def.name, &def.parameters),
            render_example(&def.name, &def.description, &def.parameters),
        ),
        None => format!(
            "tool '{name}' is not on this request's tool surface; did you mean: {}? Use listTools() or searchTools(query) to discover granted tools.",
            suggestions.join(", "),
        ),
    }
}

fn format_unknown_call_hint(name: &str, suggestions: &[String], best: Option<&ToolDef>) -> String {
    if suggestions.is_empty() {
        return format!(
            "If this was a tools.{name} call, '{name}' is not on this request's tool surface; use listTools(), searchTools(query), or Object.keys(tools) to see available tools."
        );
    }
    match best {
        Some(def) => format!(
            "If this was a tools.{name} call, '{name}' is not on this request's tool surface; closest matches: {}. Expected: {} | Example: {}. Use listTools() or searchTools(query) to discover granted tools.",
            suggestions.join(", "),
            render_signature(&def.name, &def.parameters),
            render_example(&def.name, &def.description, &def.parameters),
        ),
        None => format!(
            "If this was a tools.{name} call, '{name}' is not on this request's tool surface; closest matches: {}. Use listTools() or searchTools(query) to discover granted tools.",
            suggestions.join(", "),
        ),
    }
}

pub fn looks_like_arg_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "missing field",
        "unknown field",
        "wrong type",
        "invalid type",
        "schema mismatch",
        "tool args unparseable",
        "unparseable",
        "invalid argument",
        "invalid args",
        "invalid input",
        "missing required",
        "required field",
        "required property",
        "unknown command",
        "unknown subcommand",
        "unknown verb",
        "unknown option",
        "unknown resource",
        "expected a ",
        "expected an ",
        "expected object",
        "expected string",
        "expected array",
        "expected boolean",
        "expected number",
        "expected integer",
        "must be a ",
        "must be an ",
        "argv",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn enrich_tool_error(name: &str, error: &str, def: Option<&ToolDef>) -> String {
    if !looks_like_arg_error(error) || error.contains("describeTool(") {
        return error.to_owned();
    }
    match def {
        Some(def) => {
            let sig = render_signature(&def.name, &def.parameters);
            let ex = render_example(&def.name, &def.description, &def.parameters);
            let subcommands = declared_subcommands(&def.parameters);
            let sub_line = if subcommands.is_empty() {
                String::new()
            } else {
                format!("\nValid subcommands: {}", subcommands.join(", "))
            };
            format!(
                "{error}\nExpected signature: {sig}\nExample: {ex}{sub_line}\nCall describeTool({name:?}) for full schema."
            )
        }
        None => format!("{error}\nHint: call describeTool({name:?}) for the tool's schema."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_flat_and_command_typescript_signatures_and_examples() {
        let flat = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer"},
                "limit": {"type": "integer"}
            },
            "required": ["path"]
        });
        assert_eq!(
            render_signature("read_file", &flat),
            "read_file(args: { path: string; limit?: number; offset?: number })"
        );
        assert_eq!(
            render_example("read_file", "Read a file.", &flat),
            "await tools.read_file({ path: \"...\" })"
        );

        let command = json!({
            "type": "object",
            "properties": {
                "argv": {"type": "array", "items": {"type": "string"}},
                "options": {"type": "object", "additionalProperties": true}
            },
            "required": ["argv"]
        });
        assert_eq!(
            render_signature("config", &command),
            "config(args: { argv: string[]; options?: Record<string, unknown> }) /* also tools.config.<cmd>(...args, options?) */"
        );
        assert_eq!(
            render_example(
                "config",
                "Read/change Gents config. Copy exact agent_did from [\"agent\",\"list\"].",
                &command
            ),
            "await tools.config.agent.list()"
        );
        assert_eq!(
            render_example("sessions", "Inspect sessions.", &command),
            "await tools.sessions.help()"
        );

        assert_eq!(
            render_example("my-tool", "Run custom tool.", &json!({"type": "object"})),
            "await tools[\"my-tool\"]({})"
        );
        assert_eq!(
            render_example("ns:cmd", "Namespaced command.", &command),
            "await tools[\"ns:cmd\"].help()"
        );
        assert_eq!(
            render_signature("ns:cmd", &command),
            "ns:cmd(args: { argv: string[]; options?: Record<string, unknown> }) /* also tools[\"ns:cmd\"].<cmd>(...args, options?) */"
        );
        let union_schema = json!({
            "type": "object",
            "properties": {
                "count": {"anyOf": [{"type": "null"}, {"type": "integer", "minimum": 5}]},
                "nested": {
                    "type": "object",
                    "properties": {
                        "opt": {"type": "string"},
                        "req": {"type": "boolean"}
                    },
                    "required": ["req"]
                }
            },
            "required": ["count"]
        });
        assert_eq!(
            render_example("stats", "Stats.", &union_schema),
            "await tools.stats({ count: 5 })"
        );
        assert_eq!(
            render_signature("stats", &union_schema),
            "stats(args: { count: null | number; nested?: { req: boolean; opt?: string } })"
        );
    }

    #[test]
    fn extracts_crisp_single_line_summary() {
        assert_eq!(
            extract_summary("Read a UTF-8 file.\nSecond line ignored."),
            "Read a UTF-8 file."
        );
        assert_eq!(
            extract_summary("Supports options (e.g. limit and offset). Extra details here."),
            "Supports options (e.g. limit and offset)."
        );
        let long = "word ".repeat(40);
        let summary = extract_summary(&long);
        assert!(summary.len() <= SUMMARY_MAX_CHARS, "{summary}");
        assert!(summary.ends_with("..."), "{summary}");
    }

    #[test]
    fn searches_and_ranks_across_name_description_and_parameters() {
        let defs = vec![
            ToolDef {
                name: "config".into(),
                description: "Read and update agent configuration.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }),
            },
            ToolDef {
                name: "read_file".into(),
                description: "Read a UTF-8 file under the workspace.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "start_line": {"type": "integer"}
                    },
                    "required": ["path"]
                }),
            },
            ToolDef {
                name: "sessions".into(),
                description: "Inspect past session transcripts.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "session_id": {"type": "string"}
                    },
                    "required": ["argv"]
                }),
            },
        ];

        let hits = search_tools_from_defs(&defs, "file path", 8);
        let hits = hits.as_array().unwrap();
        assert_eq!(hits[0]["name"], "read_file");
        assert!(hits[0]["score"].as_u64().unwrap() > 0);
        assert!(hits[0]["signature"]
            .as_str()
            .unwrap()
            .contains("read_file(args:"));

        let hits = search_tools_from_defs(&defs, "transcript", 8);
        assert_eq!(hits.as_array().unwrap()[0]["name"], "sessions");
    }

    #[test]
    fn suggests_closest_tools_and_enriches_arg_errors_with_signature_and_example() {
        let available: Vec<String> = ["read_file", "write_file", "config", "sessions"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            suggest_closest("read_fil", &available, 3),
            vec!["read_file".to_owned()]
        );
        assert_eq!(
            suggest_closest("file", &available, 3),
            vec!["read_file".to_owned(), "write_file".to_owned()]
        );
        assert!(suggest_closest("zzzzzz", &available, 3).is_empty());

        let def = ToolDef {
            name: "read_file".into(),
            description: "Read a file.".into(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        };
        assert_eq!(
            enrich_tool_error("read_file", "denied", Some(&def)),
            "denied"
        );
        let enriched = enrich_tool_error("read_file", "missing field `path`", Some(&def));
        assert!(enriched.starts_with("missing field `path`\n"));
        assert!(enriched.contains("read_file(args: { path: string })"));
        assert!(enriched.contains("Example: await tools.read_file({ path: \"...\" })"));
        assert!(enriched.contains("describeTool(\"read_file\")"));
    }

    #[test]
    fn describe_multi_word_command_subcommand_falls_back_with_help_note() {
        let defs = vec![
            json!({
                "name": "db",
                "description": "Unified DefraDB tool.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "config",
                "description": "Read and update agent configuration.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "read",
                "description": "Read a file.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }),
        ];
        let host = move |raw: String| -> Result<String, HostError> {
            let req: Value = serde_json::from_str(&raw).unwrap();
            let reply = match req.get("describe") {
                Some(Value::Null) => {
                    let names: Vec<&str> =
                        defs.iter().map(|d| d["name"].as_str().unwrap()).collect();
                    json!({"result": names})
                }
                Some(name) => {
                    let target = name.as_str().unwrap();
                    match defs.iter().find(|d| d["name"].as_str() == Some(target)) {
                        Some(def) => json!({"result": def}),
                        None => {
                            json!({"error": format!("tool '{target}' is not in this request's granted tool surface")})
                        }
                    }
                }
                None => panic!("unexpected request: {raw}"),
            };
            Ok(reply.to_string())
        };

        let db_query = answer("describe db query", true, &host).unwrap();
        assert_eq!(db_query["name"], "db");
        assert_eq!(db_query["command"], true);
        assert_eq!(
            db_query["note"],
            r#"db is a single command tool; for subcommand help run script: return await tools.db.help("query"); (or await tools.db.query.help();)"#
        );

        let config_agent = answer("describe config agent", true, &host).unwrap();
        assert_eq!(config_agent["name"], "config");
        assert_eq!(config_agent["command"], true);
        assert_eq!(
            config_agent["note"],
            r#"config is a single command tool; for subcommand help run script: return await tools.config.help("agent"); (or await tools.config.agent.help();)"#
        );

        let config_help = answer("describe config help", true, &host).unwrap();
        assert_eq!(
            config_help["note"],
            r#"config is a single command tool; for subcommand help run script: return await tools.config.help();"#
        );

        let dotted_tools = answer("describe tools.db.schema", true, &host).unwrap();
        assert_eq!(dotted_tools["name"], "db");
        assert_eq!(dotted_tools["command"], true);
        assert_eq!(
            dotted_tools["note"],
            r#"db is a single command tool; for subcommand help run script: return await tools.db.help("schema"); (or await tools.db.schema.help();)"#
        );

        let dotted_bare = answer("describe db.schema", true, &host).unwrap();
        assert_eq!(dotted_bare["name"], "db");
        assert_eq!(dotted_bare["note"], dotted_tools["note"]);

        let dotted_parens = answer("describe tools.db.schema()", true, &host).unwrap();
        assert_eq!(dotted_parens["name"], "db");
        assert_eq!(dotted_parens["note"], dotted_tools["note"]);

        let dotted_trailing = answer("describe tools.db.schema.", true, &host).unwrap();
        assert_eq!(dotted_trailing["name"], "db");
        assert_eq!(dotted_trailing["note"], dotted_tools["note"]);

        let dotted_root_trailing = answer("describe tools.db.", true, &host).unwrap();
        assert_eq!(dotted_root_trailing["name"], "db");
        assert!(dotted_root_trailing.get("note").is_none());

        let bare_trailing = answer("describe db.", true, &host).unwrap();
        assert_eq!(bare_trailing["name"], "db");
        assert!(bare_trailing.get("note").is_none());

        let reserved_prop = answer("describe tools.db.name", true, &host).unwrap();
        assert_eq!(reserved_prop["name"], "db");
        assert_eq!(
            reserved_prop["note"],
            r#"db is a single command tool; for subcommand help run script: return await tools.db.help("name");"#
        );

        let reserved_then = answer("describe tools.db.then", true, &host).unwrap();
        assert_eq!(reserved_then["name"], "db");
        assert_eq!(
            reserved_then["note"],
            r#"db is a single command tool; for subcommand help run script: return await tools.db.help("then");"#
        );

        let dotted_deep = answer("describe tools.db.schema.collection", true, &host).unwrap();
        assert_eq!(dotted_deep["name"], "db");
        assert_eq!(
            dotted_deep["note"],
            r#"db is a single command tool; for subcommand help run script: return await tools.db.help("schema", "collection");"#
        );

        let prefixed_root_cmd = answer("describe tools.db", true, &host).unwrap();
        assert_eq!(prefixed_root_cmd["name"], "db");
        assert!(prefixed_root_cmd.get("note").is_none());

        let prefixed_root_flat = answer("describe tools.read", true, &host).unwrap();
        assert_eq!(prefixed_root_flat["name"], "read");
        assert!(prefixed_root_flat.get("note").is_none());

        // Non-command tool still fails rather than returning a command-tool note.
        let flat_err = answer("describe read extra", true, &host).unwrap_err();
        assert!(flat_err.contains("read extra"), "{flat_err}");

        let dotted_flat_err = answer("describe tools.read.extra", true, &host).unwrap_err();
        assert!(
            dotted_flat_err.contains("tools.read.extra"),
            "{dotted_flat_err}"
        );
    }
}
