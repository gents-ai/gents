use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::test_support;
use crate::tool_call_lifecycle::FailureClass;

mod envelope;
pub use envelope::{ToolCallEnvelope, ToolCallExtensions};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error(transparent)]
    Admission(#[from] crate::tool_policy::presentation::AdmissionRefusal),
    #[error("tool call error: {0}")]
    ToolCallError(#[from] Box<dyn std::error::Error + Send + Sync>),
    #[error("tool json error: {0}")]
    JsonError(#[from] serde_json::Error),
    #[error("tool args unparseable ({kind}): {reason}")]
    UnparseableArgs {
        kind: UnparseableArgsKind,
        reason: String,
    },
    #[error("{text}")]
    ReportedFailure { class: FailureClass, text: String },
    #[error("{text}")]
    CommandTimedOut { text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnparseableArgsKind {
    Truncated,
    Malformed,
    UnknownField,
    MissingField,
    WrongType,
    Schema,
}

impl std::fmt::Display for UnparseableArgsKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UnparseableArgsKind::Truncated => f.write_str("truncated"),
            UnparseableArgsKind::Malformed => f.write_str("malformed"),
            UnparseableArgsKind::UnknownField => f.write_str("unknown field"),
            UnparseableArgsKind::MissingField => f.write_str("missing field"),
            UnparseableArgsKind::WrongType => f.write_str("wrong type"),
            UnparseableArgsKind::Schema => f.write_str("schema mismatch"),
        }
    }
}

/// A read footprint is a promise from the tool owner that the call has no
/// mutating effects. Non-mutating observation receipts may be deferred. Untrusted tools must use
/// the default barrier, regardless of their advertised metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolFootprint {
    Read,
    Barrier,
}

/// Provenance passed explicitly to tools for the currently claimed request.
#[derive(Debug, Clone)]
pub struct ToolRequestContext {
    pub request_id: String,
    pub request_doc_id: String,
    pub node_did: String,
    pub agent_did: String,
    pub session_id: String,
    pub caused_by_source_doc_id: Option<String>,
    pub admitted_client: Option<AdmittedClientContext>,
    pub withhold_ask: bool,
}

#[derive(Debug, Clone)]
pub struct AdmittedClientContext {
    pub signer_did: String,
    pub request_doc_id: String,
    pub session_doc_id: String,
    pub agent_doc_id: String,
}

pub trait Tool: Sized + Send + Sync {
    const NAME: &'static str;
    const EMITS_COMMAND_ENVELOPE: bool = false;
    type Error: std::error::Error + Send + Sync + 'static;
    type Args: for<'a> Deserialize<'a> + Send + Sync;
    type Output: Serialize;

    fn name(&self) -> String {
        Self::NAME.to_string()
    }

    fn definition(&self, prompt: String) -> impl Future<Output = ToolDefinition> + Send;

    /// The definition offered to the model for the call `context` describes;
    /// a tool whose definition depends on the request overrides this.
    fn definition_for(
        &self,
        prompt: String,
        _context: &ToolCallEnvelope,
    ) -> impl Future<Output = ToolDefinition> + Send {
        self.definition(prompt)
    }

    fn call(
        &self,
        args: Self::Args,
        context: &ToolCallEnvelope,
    ) -> impl Future<Output = Result<Self::Output, Self::Error>> + Send;

    fn call_with_request(
        &self,
        args: Self::Args,
        context: &ToolCallEnvelope,
        _request: &ToolRequestContext,
    ) -> impl Future<Output = Result<Self::Output, Self::Error>> + Send {
        self.call(args, context)
    }

    /// Producer receipts travel through the existing dispatch and terminal
    /// owners. Returning them does not commit data or publish a tool terminal.
    fn deferred_writes(
        &self,
        _output: &Self::Output,
    ) -> Option<crate::live_output::DeferredToolWrites> {
        None
    }

    fn footprint(&self, _args: &Self::Args, _context: &ToolCallEnvelope) -> ToolFootprint {
        ToolFootprint::Barrier
    }

    fn admit(&self, _args: &Self::Args, _context: &ToolCallEnvelope) -> Result<(), Self::Error> {
        Ok(())
    }

    fn into_dyn_error(error: Self::Error) -> ToolError {
        ToolError::ToolCallError(Box::new(error))
    }
}

#[derive(Debug)]
pub struct ToolDispatchResult {
    pub result: Result<String, ToolError>,
    pub plugin_receipt: Option<gents_protocol::plugin::PluginExecutionReceipt>,
    /// Writes the tool deferred to the terminal of this call.
    pub deferred_writes: Option<crate::live_output::DeferredToolWrites>,
}

pub trait ToolDyn: Send + Sync {
    /// Whether the model is not shown this tool (`hidden_tool_names`); a
    /// wrapper reports what it wraps.
    fn hidden(&self) -> bool;
    fn name(&self) -> String;
    fn definition<'a>(&'a self, prompt: String) -> BoxFuture<'a, ToolDefinition>;

    /// The definition offered to the model for the call `context` describes.
    fn definition_for<'a>(
        &'a self,
        prompt: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDefinition> {
        self.definition(prompt)
    }

    fn call<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>>;

    fn call_with_receipt<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDispatchResult> {
        Box::pin(async move {
            ToolDispatchResult {
                result: self.call(args, context).await,
                plugin_receipt: None,
                deferred_writes: None,
            }
        })
    }

    fn call_with_request<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
        _request: &'a ToolRequestContext,
    ) -> BoxFuture<'a, ToolDispatchResult> {
        self.call_with_receipt(args, context)
    }

    fn footprint(&self, _args: &str, _context: &ToolCallEnvelope) -> ToolFootprint {
        ToolFootprint::Barrier
    }

    fn emits_command_envelope(&self) -> bool {
        false
    }

    fn admit(&self, _args: &str, _context: &ToolCallEnvelope) -> Result<(), ToolError> {
        Ok(())
    }
}

fn serialize_tool_output(output: impl Serialize) -> serde_json::Result<String> {
    match serde_json::to_value(output)? {
        serde_json::Value::String(text) => Ok(text),
        value => Ok(value.to_string()),
    }
}

impl<T> ToolDyn for T
where
    T: Tool,
{
    fn hidden(&self) -> bool {
        false
    }
    fn name(&self) -> String {
        Tool::name(self)
    }

    fn emits_command_envelope(&self) -> bool {
        T::EMITS_COMMAND_ENVELOPE
    }

    fn definition<'a>(&'a self, prompt: String) -> BoxFuture<'a, ToolDefinition> {
        Box::pin(<Self as Tool>::definition(self, prompt))
    }

    fn definition_for<'a>(
        &'a self,
        prompt: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDefinition> {
        Box::pin(<Self as Tool>::definition_for(self, prompt, context))
    }

    fn call<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            <Self as ToolDyn>::call_with_receipt(self, args, context)
                .await
                .result
        })
    }

    fn call_with_receipt<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDispatchResult> {
        Box::pin(dispatch_typed(self, args, None, context))
    }

    fn call_with_request<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
        request: &'a ToolRequestContext,
    ) -> BoxFuture<'a, ToolDispatchResult> {
        Box::pin(dispatch_typed(self, args, Some(request), context))
    }

    fn footprint(&self, args: &str, context: &ToolCallEnvelope) -> ToolFootprint {
        parse_tool_args::<<Self as Tool>::Args>(args)
            .map(|parsed| <Self as Tool>::footprint(self, &parsed, context))
            .unwrap_or(ToolFootprint::Barrier)
    }

    fn admit(&self, args: &str, context: &ToolCallEnvelope) -> Result<(), ToolError> {
        match parse_tool_args::<<Self as Tool>::Args>(args) {
            Ok(parsed) => <Self as Tool>::admit(self, &parsed, context)
                .map_err(<Self as Tool>::into_dyn_error),
            Err(_) => Ok(()),
        }
    }
}

async fn dispatch_typed<T>(
    tool: &T,
    args: String,
    request: Option<&ToolRequestContext>,
    context: &ToolCallEnvelope,
) -> ToolDispatchResult
where
    T: Tool,
{
    let output = async {
        let parsed = parse_tool_args::<T::Args>(&args)?;
        match request {
            Some(request) => <T as Tool>::call_with_request(tool, parsed, context, request).await,
            None => <T as Tool>::call(tool, parsed, context).await,
        }
        .map_err(T::into_dyn_error)
    }
    .await;
    let (result, deferred_writes) = match output {
        Ok(output) => {
            let writes = <T as Tool>::deferred_writes(tool, &output);
            (
                serialize_tool_output(output).map_err(ToolError::JsonError),
                writes,
            )
        }
        Err(error) => (Err(error), None),
    };
    ToolDispatchResult {
        result,
        plugin_receipt: None,
        deferred_writes,
    }
}

struct RequestBoundTool {
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    index: usize,
    request: Arc<ToolRequestContext>,
}

impl ToolDyn for RequestBoundTool {
    fn hidden(&self) -> bool {
        self.tools[self.index].hidden()
    }
    fn name(&self) -> String {
        self.tools[self.index].name()
    }
    fn definition<'a>(&'a self, prompt: String) -> BoxFuture<'a, ToolDefinition> {
        self.tools[self.index].definition(prompt)
    }
    fn definition_for<'a>(
        &'a self,
        prompt: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDefinition> {
        self.tools[self.index].definition_for(prompt, context)
    }
    fn call<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move { self.call_with_receipt(args, context).await.result })
    }
    fn call_with_receipt<'a>(
        &'a self,
        args: String,
        context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDispatchResult> {
        self.tools[self.index].call_with_request(args, context, &self.request)
    }
    fn footprint(&self, args: &str, context: &ToolCallEnvelope) -> ToolFootprint {
        self.tools[self.index].footprint(args, context)
    }
    fn emits_command_envelope(&self) -> bool {
        self.tools[self.index].emits_command_envelope()
    }
    fn admit(&self, args: &str, context: &ToolCallEnvelope) -> Result<(), ToolError> {
        self.tools[self.index].admit(args, context)
    }
}

pub fn tool_included_for_request(tool: &dyn ToolDyn, withhold_ask: bool) -> bool {
    !withhold_ask || tool.name() != gents_protocol::tool_names::ASK_TOOL_NAME
}

pub fn effective_tool_count(tools: &[Box<dyn ToolDyn>], withhold_ask: bool) -> usize {
    tools
        .iter()
        .filter(|tool| tool_included_for_request(tool.as_ref(), withhold_ask))
        .count()
}

pub fn filter_request_tools(
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    withhold_ask: bool,
) -> Arc<Vec<Box<dyn ToolDyn>>> {
    if !withhold_ask {
        return tools;
    }
    bind_request_tools(
        tools,
        ToolRequestContext {
            request_id: String::new(),
            request_doc_id: String::new(),
            node_did: String::new(),
            agent_did: String::new(),
            session_id: String::new(),
            caused_by_source_doc_id: None,
            admitted_client: None,
            withhold_ask: true,
        },
    )
}

pub fn bind_request_tools(
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    request: ToolRequestContext,
) -> Arc<Vec<Box<dyn ToolDyn>>> {
    let withhold_ask = request.withhold_ask;
    let request = Arc::new(request);
    Arc::new(
        (0..tools.len())
            .filter(|&index| tool_included_for_request(tools[index].as_ref(), withhold_ask))
            .map(|index| {
                Box::new(RequestBoundTool {
                    tools: tools.clone(),
                    index,
                    request: request.clone(),
                }) as Box<dyn ToolDyn>
            })
            .collect(),
    )
}

pub fn parse_tool_args<A>(args: &str) -> Result<A, ToolError>
where
    A: for<'de> Deserialize<'de>,
{
    let value = match serde_json::from_str::<serde_json::Value>(args) {
        Ok(value) => value,
        Err(first_error) => {
            if let Some(repaired) = repair_tool_arguments(args) {
                serde_json::from_str::<serde_json::Value>(&repaired)
                    .map_err(|second_error| unparseable_args_error(&second_error))?
            } else {
                return Err(unparseable_args_error(&first_error));
            }
        }
    };

    serde_json::from_value::<A>(value).map_err(schema_args_error)
}

fn unparseable_args_error(error: &serde_json::Error) -> ToolError {
    ToolError::UnparseableArgs {
        kind: UnparseableArgsKind::Malformed,
        reason: error.to_string(),
    }
}

pub(crate) fn with_provider_token_limit(error: ToolError, token_limit: bool) -> ToolError {
    match error {
        ToolError::UnparseableArgs {
            kind: UnparseableArgsKind::Malformed,
            reason,
        } if token_limit => ToolError::UnparseableArgs {
            kind: UnparseableArgsKind::Truncated,
            reason,
        },
        other => other,
    }
}

/// External premise: `serde_json::Error` exposes only a coarse category
/// (`Data` for every schema mismatch); which mismatch it was exists only in
/// serde's fixed message prefixes (`unknown field`, `missing field`,
/// `invalid type`).
fn schema_args_error(error: serde_json::Error) -> ToolError {
    let raw = error.to_string();
    let kind = if raw.starts_with("unknown field") {
        UnparseableArgsKind::UnknownField
    } else if raw.starts_with("missing field") {
        UnparseableArgsKind::MissingField
    } else if raw.starts_with("invalid type") {
        UnparseableArgsKind::WrongType
    } else {
        UnparseableArgsKind::Schema
    };
    // Unknown/missing-field diagnostics contain only schema vocabulary.
    // Type/value diagnostics can echo the supplied value, so retain only the
    // declared expectation — never reflect arbitrary argument contents
    // (which may include credentials) in retry guidance.
    let reason = match kind {
        UnparseableArgsKind::UnknownField | UnparseableArgsKind::MissingField => raw,
        UnparseableArgsKind::WrongType => raw
            .split_once(", expected ")
            .map(|(_, expected)| format!("wrong JSON type; expected {expected}"))
            .unwrap_or_else(|| "wrong JSON type for a declared field".to_string()),
        UnparseableArgsKind::Schema => {
            "arguments do not match the declared tool schema".to_string()
        }
        UnparseableArgsKind::Truncated | UnparseableArgsKind::Malformed => unreachable!(),
    };
    let reason = reason.chars().take(512).collect();
    ToolError::UnparseableArgs { kind, reason }
}

pub fn repair_tool_arguments(raw: &str) -> Option<String> {
    let escaped = escape_lone_backslashes(raw);
    let escaped = escape_control_characters_in_strings(&escaped);
    if escaped == raw {
        None
    } else {
        Some(escaped)
    }
}

fn escape_lone_backslashes(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len() + 8);
    let mut chars = raw.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match bytes.get(idx + 1).copied() {
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                out.push('\\');
                if let Some((_, next)) = chars.next() {
                    out.push(next);
                }
            }
            Some(b'u') if is_valid_unicode_escape(bytes, idx) => {
                out.push('\\');
                if let Some((_, next)) = chars.next() {
                    out.push(next);
                }
            }
            _ => out.push_str("\\\\"),
        }
    }
    out
}

fn is_valid_unicode_escape(bytes: &[u8], backslash_idx: usize) -> bool {
    let hex_start = backslash_idx + 2;
    bytes
        .get(hex_start..hex_start + 4)
        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
}

fn escape_control_characters_in_strings(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    let mut in_string = false;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        match ch {
            '\\' => {
                out.push(ch);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '"' => {
                in_string = false;
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out
}

pub fn normalize_tool_call_arguments(
    seam: &'static str,
    tool_name: &str,
    arguments: &serde_json::Value,
) -> serde_json::Value {
    use serde_json::Value;
    match arguments {
        Value::Object(_) => arguments.clone(),
        Value::Null => Value::Object(serde_json::Map::new()),
        Value::String(raw) if raw.trim().is_empty() => Value::Object(serde_json::Map::new()),
        Value::String(raw) => {
            let parsed = serde_json::from_str::<Value>(raw).ok().or_else(|| {
                repair_tool_arguments(raw)
                    .and_then(|repaired| serde_json::from_str::<Value>(&repaired).ok())
            });
            match parsed {
                Some(Value::Object(map)) => Value::Object(map),
                _ => {
                    warn_nonobject_arguments_coerced(seam, tool_name, arguments);
                    Value::Object(serde_json::Map::new())
                }
            }
        }
        _ => {
            warn_nonobject_arguments_coerced(seam, tool_name, arguments);
            Value::Object(serde_json::Map::new())
        }
    }
}

/// Bounds provider-supplied argument text included in coercion warning logs.
const COERCION_WARN_SNIPPET_CHARS: usize = 256;

fn warn_nonobject_arguments_coerced(seam: &str, tool_name: &str, arguments: &serde_json::Value) {
    let rendered = arguments.to_string();
    let truncated: String = rendered.chars().take(COERCION_WARN_SNIPPET_CHARS).collect();
    tracing::warn!(
        seam,
        tool = tool_name,
        payload_bytes = rendered.len(),
        payload = %truncated,
        "non-object tool-call arguments coerced to an empty object at the provider boundary"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::doubles::{ReceiptTool, RequestProbe};
    use serde::Deserialize;

    #[nuclei::test]
    async fn typed_dispatch_emits_receipts_only_after_one_successful_call() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tool = ReceiptTool(AtomicUsize::new(0));
        let success = ToolDyn::call_with_receipt(
            &tool,
            "true".into(),
            &crate::tool::ToolCallEnvelope::default(),
        )
        .await;
        assert_eq!(success.result.unwrap(), "visible output");
        assert_eq!(
            success.deferred_writes.unwrap().downcast_ref::<u64>(),
            Some(&17)
        );
        assert!(success.plugin_receipt.is_none());
        assert_eq!(tool.0.load(Ordering::SeqCst), 1);
        let failure = ToolDyn::call_with_receipt(
            &tool,
            "false".into(),
            &crate::tool::ToolCallEnvelope::default(),
        )
        .await;
        assert!(failure.result.is_err());
        assert!(failure.deferred_writes.is_none());
        assert_eq!(tool.0.load(Ordering::SeqCst), 2);
        let invalid = ToolDyn::call_with_receipt(
            &tool,
            "{}".into(),
            &crate::tool::ToolCallEnvelope::default(),
        )
        .await;
        assert!(invalid.result.is_err());
        assert!(invalid.deferred_writes.is_none());
        assert_eq!(tool.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            ToolDyn::call(
                &tool,
                "true".into(),
                &crate::tool::ToolCallEnvelope::default()
            )
            .await
            .unwrap(),
            "visible output"
        );
        assert_eq!(tool.0.load(Ordering::SeqCst), 3);
    }

    #[nuclei::test]
    async fn request_bound_dispatch_keeps_concurrent_contexts_separate() {
        let shared: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![
            Box::new(RequestProbe),
            Box::new(ReceiptTool(std::sync::atomic::AtomicUsize::new(0))),
        ]);
        let context = |request: &str, agent: &str| ToolRequestContext {
            request_id: request.into(),
            request_doc_id: request.into(),
            node_did: "node".into(),
            agent_did: agent.into(),
            session_id: "session".into(),
            caused_by_source_doc_id: None,
            admitted_client: None,
            withhold_ask: false,
        };
        let first = bind_request_tools(shared.clone(), context("one", "alice"));
        let second = bind_request_tools(shared, context("two", "bob"));
        let envelope = crate::tool::ToolCallEnvelope::default();
        let (a, b) = nuclei::join!(
            first[0].call_with_receipt("true".into(), &envelope),
            second[0].call_with_receipt("true".into(), &envelope)
        );
        assert_eq!(a.result.unwrap(), "one:alice");
        assert_eq!(b.result.unwrap(), "two:bob");
        let receipt = first[1]
            .call_with_receipt("true".into(), &crate::tool::ToolCallEnvelope::default())
            .await;
        assert_eq!(receipt.result.unwrap(), "visible output");
        assert_eq!(
            receipt.deferred_writes.unwrap().downcast_ref::<u64>(),
            Some(&17)
        );
    }

    #[test]
    fn bind_request_tools_withholds_ask_only_when_requested() {
        let shared: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![
            Box::new(RequestProbe),
            Box::new(test_support::fixed_tool::FixedTool::new(
                gents_protocol::tool_names::ASK_TOOL_NAME,
                "asked",
            )),
        ]);
        let context = |withhold_ask: bool| ToolRequestContext {
            request_id: "req".into(),
            request_doc_id: "doc".into(),
            node_did: "node".into(),
            agent_did: "agent".into(),
            session_id: "session".into(),
            caused_by_source_doc_id: None,
            admitted_client: None,
            withhold_ask,
        };
        let normal = bind_request_tools(shared.clone(), context(false));
        let withheld = bind_request_tools(shared.clone(), context(true));
        assert_eq!(
            normal.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            vec!["request_probe", "ask"]
        );
        assert_eq!(
            withheld.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            vec!["request_probe"]
        );
        assert_eq!(effective_tool_count(&shared, false), 2);
        assert_eq!(effective_tool_count(&shared, true), 1);
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Sample {
        report_type: String,
        body: String,
        findings: Vec<String>,
    }

    #[derive(Debug, Deserialize)]
    struct SingleField {
        note: String,
    }

    #[derive(Debug, Deserialize)]
    struct DescribeToolArgs {
        tool_name: String,
    }

    #[test]
    fn repair_fixes_lone_backslashes_and_control_chars_without_closing_truncation() {
        let repaired = repair_tool_arguments(r#"{"body":"line\nwith \d and a quote \" here"}"#)
            .expect("should repair lone backslashes");
        let value: serde_json::Value = serde_json::from_str(&repaired).unwrap();
        let body = value["body"].as_str().unwrap();
        assert!(body.contains('\n') && body.contains("\\d") && body.contains('"'));

        let salvaged = repair_tool_arguments(test_support::CORRUPT_TOOL_ARGS_589)
            .expect("repair control chars");
        let salvaged: serde_json::Value = serde_json::from_str(&salvaged).unwrap();
        assert_eq!(salvaged["tool_name"], "list_hosts");
        let parsed: DescribeToolArgs =
            parse_tool_args(test_support::CORRUPT_TOOL_ARGS_589).expect("salvage typed args");
        assert_eq!(parsed.tool_name, "list_hosts");

        assert!(repair_tool_arguments("{\n  \"a\": 1\n}").is_none());
        assert!(repair_tool_arguments(
            r#"{"report_type":"steward","body":"partial body that got cut"#
        )
        .is_none());
    }

    #[test]
    fn parse_tool_args_classifies_schema_errors_and_rejects_truncation() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            argv: Vec<String>,
        }

        let parsed = parse_tool_args::<Args>(r#"{"argv":["ls"]}"#).expect("schema must accept");
        assert_eq!(parsed.argv, ["ls"]);

        for (raw, expected) in [
            (
                r#"{"persona_name":"review"}"#,
                UnparseableArgsKind::UnknownField,
            ),
            (r#"{}"#, UnparseableArgsKind::MissingField),
        ] {
            let error = parse_tool_args::<Args>(raw).expect_err("schema must reject");
            assert!(matches!(
                error,
                ToolError::UnparseableArgs { kind, .. } if kind == expected
            ));
        }

        let ToolError::UnparseableArgs { kind, reason } =
            parse_tool_args::<Args>(r#"{"argv":"credential-like-value"}"#).unwrap_err()
        else {
            panic!("typed schema error required")
        };
        assert_eq!(kind, UnparseableArgsKind::WrongType);
        assert!(
            reason.contains("expected a sequence") && !reason.contains("credential-like-value")
        );

        let cut = r#"{"note":"a long note that got cut o"#;
        assert_eq!(
            parse_tool_args::<SingleField>(&format!("{cut}\"}}"))
                .unwrap()
                .note,
            "a long note that got cut o"
        );
        for truncated in [cut, "{\"note\":\"line one\nline two that got cut"] {
            assert!(matches!(
                parse_tool_args::<SingleField>(truncated),
                Err(ToolError::UnparseableArgs {
                    kind: UnparseableArgsKind::Malformed,
                    ..
                })
            ));
        }

        let escaped_cut =
            r#"{"report_type":"steward C:\drive","body":"the cluster is healthy, node C is"#;
        assert_ne!(
            serde_json::from_str::<Sample>(escaped_cut)
                .unwrap_err()
                .classify(),
            serde_json::error::Category::Eof
        );
        assert!(matches!(
            parse_tool_args::<Sample>(escaped_cut),
            Err(ToolError::UnparseableArgs {
                kind: UnparseableArgsKind::Malformed,
                ..
            })
        ));
    }

    #[test]
    fn normalize_salvages_corrupt_strings_coerces_non_objects_and_is_idempotent() {
        let normalize = |v: &serde_json::Value| normalize_tool_call_arguments("test", "echo", v);
        let corrupt = serde_json::Value::String(test_support::CORRUPT_TOOL_ARGS_589.into());
        let salvaged = normalize(&corrupt);
        assert!(salvaged.is_object() && salvaged["tool_name"] == "list_hosts");

        for poison in [
            serde_json::json!("[]"),
            serde_json::json!("[1,2]"),
            serde_json::json!("123"),
            serde_json::json!("true"),
            serde_json::json!("null"),
            serde_json::json!("\"any string\""),
            serde_json::json!("not json at all"),
            serde_json::json!("{\"a\":"),
            serde_json::json!([]),
            serde_json::json!([1, 2]),
            serde_json::json!(123),
            serde_json::json!(true),
        ] {
            assert_eq!(normalize(&poison), serde_json::json!({}), "{poison:?}");
        }

        for value in [
            serde_json::json!({"city": "NYC"}),
            serde_json::json!("[]"),
            serde_json::json!("{\"a\": 1}"),
            serde_json::Value::Null,
            serde_json::json!([1]),
            corrupt,
        ] {
            let once = normalize(&value);
            assert_eq!(normalize(&once), once);
        }
    }
}
