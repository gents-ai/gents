use serde_json::Value;

use super::{OutputSegment, OutputSegmentShape, OutputSource, TranscriptMessage};
use crate::graphql::{escape_graphql_string, graphql_input_literal, GraphqlError};
use crate::session::filed_under_filter;

pub const AGENT_OUTPUT_SEGMENT_FIELDS: &str = "node_did requester_did session_id \
request_doc_id source ordinal writer runs stream_bytes_after payload close created_at _docID";

pub const AGENT_OUTPUT_SEGMENT_SHAPE_FIELDS: &str = "node_did requester_did session_id \
request_doc_id source ordinal writer runs stream_bytes_after close created_at _docID";

pub const AGENT_MESSAGE_FIELDS: &str = "message_key session_id node_did requester_did \
request_doc_id publication outcome sequence role native_id blocks created_at _docID";

pub const AGENT_MESSAGE_FIELDS_WITH_VERSION: &str =
    "message_key session_id node_did requester_did \
request_doc_id publication outcome sequence role native_id blocks created_at _docID \
_version { cid height fieldName }";

#[derive(Debug, thiserror::Error)]
pub enum CanonicalRowError {
    #[error("{collection} row omitted _docID")]
    MissingDocId { collection: &'static str },
    #[error("{collection} row is not an object")]
    NotAnObject { collection: &'static str },
    #[error("decoding canonical {collection}")]
    Decode {
        collection: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("serializing canonical {collection}")]
    Encode {
        collection: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error(transparent)]
    Blocks(serde_json::Error),
    #[error(fmt = crate::error_chain::held)]
    Graphql(#[from] GraphqlError),
}

#[derive(Debug, Clone)]
pub struct OutputSegmentRow {
    pub doc_id: String,
    pub segment: OutputSegment,
}

#[derive(Debug, Clone)]
pub struct OutputSegmentShapeRow {
    pub doc_id: String,
    pub shape: OutputSegmentShape,
}

#[derive(Debug, Clone)]
pub struct TranscriptMessageRow {
    pub doc_id: String,
    pub message: TranscriptMessage,
}

fn split_physical_doc_id(
    row: &Value,
    collection: &'static str,
) -> Result<(String, Value), CanonicalRowError> {
    let doc_id = row
        .get("_docID")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or(CanonicalRowError::MissingDocId { collection })?
        .to_string();
    let mut document = row.clone();
    document
        .as_object_mut()
        .ok_or(CanonicalRowError::NotAnObject { collection })?
        .remove("_docID");
    Ok((doc_id, document))
}

pub fn decode_output_segment_row(row: &Value) -> Result<OutputSegmentRow, CanonicalRowError> {
    let collection = "AgentOutputSegment";
    let (doc_id, document) = split_physical_doc_id(row, collection)?;
    let segment: OutputSegment = serde_json::from_value(document)
        .map_err(|source| CanonicalRowError::Decode { collection, source })?;
    Ok(OutputSegmentRow { doc_id, segment })
}

pub fn decode_output_segment_shape_row(
    row: &Value,
) -> Result<OutputSegmentShapeRow, CanonicalRowError> {
    let collection = "AgentOutputSegment";
    let (doc_id, document) = split_physical_doc_id(row, collection)?;
    let shape: OutputSegmentShape = serde_json::from_value(document)
        .map_err(|source| CanonicalRowError::Decode { collection, source })?;
    Ok(OutputSegmentShapeRow { doc_id, shape })
}

pub fn decode_transcript_message_row(
    row: &Value,
) -> Result<TranscriptMessageRow, CanonicalRowError> {
    let collection = "AgentMessage";
    let (doc_id, document) = split_physical_doc_id(row, collection)?;
    let message: TranscriptMessage = serde_json::from_value(document)
        .map_err(|source| CanonicalRowError::Decode { collection, source })?;
    Ok(TranscriptMessageRow { doc_id, message })
}

/// The physical request whose output is read, and the session it is filed
/// under. A record's own request and session text is its writer's, so a reader
/// takes only records the policy admitted into that session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestOutputScope<'a> {
    pub node_did: &'a str,
    pub session_id: &'a str,
    pub request_doc_id: &'a str,
}

impl<'a> RequestOutputScope<'a> {
    pub fn of_segment(segment: &'a OutputSegment) -> Self {
        Self {
            node_did: &segment.node_did,
            session_id: &segment.session_id,
            request_doc_id: &segment.request_doc_id,
        }
    }
}

pub fn request_output_segments_filter(scope: RequestOutputScope<'_>) -> String {
    format!(
        "request_doc_id: {{ _eq: \"{}\" }}, {}",
        escape_graphql_string(scope.request_doc_id),
        filed_under_filter(scope.node_did, scope.session_id)
    )
}

pub fn filed_request_output_segments_query(scope: RequestOutputScope<'_>) -> String {
    let filter = request_output_segments_filter(scope);
    format!("{{ AgentOutputSegment(filter: {{ {filter} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}")
}

pub fn source_output_segments_filter(
    scope: RequestOutputScope<'_>,
    source: &OutputSource,
) -> Result<String, CanonicalRowError> {
    let request = request_output_segments_filter(scope);
    let discriminator = graphql_input_literal(&output_source_discriminator(source))?;
    Ok(format!("{request}, source: {discriminator}"))
}

/// DefraDB indexes JSON leaves, not whole objects. Readers must check complete
/// typed source equality after this discriminator lookup, without a row limit
/// that could hide conflicting observations of the same source.
pub fn source_output_segments_query(
    scope: RequestOutputScope<'_>,
    source: &OutputSource,
) -> Result<String, CanonicalRowError> {
    let filter = source_output_segments_filter(scope, source)?;
    Ok(format!(
        "{{ AgentOutputSegment(filter: {{ {filter} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"
    ))
}

pub fn source_output_segment_shapes_query(
    scope: RequestOutputScope<'_>,
    source: &OutputSource,
) -> Result<String, CanonicalRowError> {
    let filter = source_output_segments_filter(scope, source)?;
    Ok(format!(
        "{{ AgentOutputSegment(filter: {{ {filter} }}) {{ {AGENT_OUTPUT_SEGMENT_SHAPE_FIELDS} }} }}"
    ))
}

pub fn output_segment_document_query(node_did: &str, session_id: &str, doc_id: &str) -> String {
    format!(
        "{{ AgentOutputSegment(filter: {{ _docID: {{ _eq: \"{}\" }}, {} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}",
        escape_graphql_string(doc_id),
        filed_under_filter(node_did, session_id)
    )
}

/// DefraDB JSON filters match indexed scalar leaves. This discriminator may
/// also match another typed source; callers must verify full source equality.
pub fn output_source_discriminator(source: &OutputSource) -> Value {
    match source {
        OutputSource::ProviderTurn { turn_index, .. } => {
            serde_json::json!({"turn_index": {"_eq": turn_index}})
        }
        OutputSource::ToolCall { tool_call_doc_id }
        | OutputSource::ToolEffectArguments { tool_call_doc_id } => {
            serde_json::json!({"tool_call_doc_id": {"_eq": tool_call_doc_id}})
        }
        OutputSource::Authored { key } => serde_json::json!({"key": {"_eq": key}}),
    }
}

pub fn request_output_facts_query(scope: RequestOutputScope<'_>) -> String {
    let filter = request_output_segments_filter(scope);
    format!(
        r#"{{
            AgentOutputSegment(filter: {{ {filter} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }}
            AgentMessage(filter: {{ {filter} }}) {{ {AGENT_MESSAGE_FIELDS} }}
        }}"#
    )
}

pub fn decode_scoped_request_output_segments(
    rows: &[Value],
    node_did: &str,
    session_id: Option<&str>,
    requester_did: Option<&str>,
) -> Result<Vec<OutputSegmentRow>, CanonicalRowError> {
    decode_scoped_canonical_rows(
        rows,
        node_did,
        session_id,
        requester_did,
        decode_output_segment_row,
    )
}

pub fn decode_scoped_request_output_segment_shapes(
    rows: &[Value],
    node_did: &str,
    session_id: Option<&str>,
    requester_did: Option<&str>,
) -> Result<Vec<OutputSegmentShapeRow>, CanonicalRowError> {
    decode_scoped_canonical_rows(
        rows,
        node_did,
        session_id,
        requester_did,
        decode_output_segment_shape_row,
    )
}

pub fn decode_scoped_canonical_rows<T, E, F>(
    rows: &[Value],
    node_did: &str,
    session_id: Option<&str>,
    requester_did: Option<&str>,
    decode: F,
) -> Result<Vec<T>, E>
where
    F: Fn(&Value) -> Result<T, E>,
{
    fn text<'a>(row: &'a Value, field: &str) -> Option<&'a str> {
        row.get(field).and_then(Value::as_str)
    }
    rows.iter()
        .filter(|row| {
            text(row, "node_did") == Some(node_did)
                && text(row, "requester_did") == requester_did
                && session_id.is_none_or(|session| text(row, "session_id") == Some(session))
        })
        .map(decode)
        .collect()
}

/// The document travels as a typed GraphQL variable, never as rendered
/// GraphQL text: JSON keys and JSON empty arrays are preserved verbatim by
/// the variable encoder and are not nillable SDL lists.
pub const CREATE_AGENT_OUTPUT_SEGMENT_MUTATION: &str = "mutation($input: \
AgentOutputSegmentMutationInputArg!) { create_AgentOutputSegment(input: $input) { _docID } }";

pub const CREATE_AGENT_MESSAGE_MUTATION: &str = "mutation($input: \
AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }";

pub fn authored_message_key(request_doc_id: &str, key: &str) -> String {
    format!("authored:{request_doc_id}:{key}")
}

pub fn provider_message_key(request_doc_id: &str, source: &OutputSource) -> String {
    format!(
        "provider:{request_doc_id}:{}",
        serde_json::to_string(source).expect("an output source encodes as JSON")
    )
}

pub fn provider_turn_index(message_key: &str, request_doc_id: &str) -> Option<u32> {
    let prefix = format!("provider:{request_doc_id}:");
    let encoded = message_key.strip_prefix(&prefix)?;
    let source: OutputSource = serde_json::from_str(encoded).ok()?;
    match source {
        OutputSource::ProviderTurn {
            scope, turn_index, ..
        } if scope.kind == crate::rendered_request::CaptureScopeKind::Inference => Some(turn_index),
        _ => None,
    }
}

/// Lean `SessionFork.runtimeContextKey`: the runtime's per-request
/// `<context>` row, named by its key alone so a fork copy, which drops its
/// request, still is one.
pub fn is_runtime_context_key(message_key: &str) -> bool {
    matches!(
        message_key.split(':').collect::<Vec<_>>().as_slice(),
        ["authored", request, "context"] if !request.is_empty()
    )
}

pub fn folded_request_doc_id(key: &str) -> Option<&str> {
    let mut parts = key.splitn(2, "folded:");
    parts.next()?;
    let after = parts.next()?;
    if after.is_empty() {
        return None;
    }
    Some(after)
}

pub fn user_request_doc_id(message_key: &str) -> Option<&str> {
    let mut parts = message_key.splitn(3, ':');
    let prefix = parts.next()?;
    let request_doc_id = parts.next()?;
    let kind = parts.next()?;
    if prefix != "authored" || request_doc_id.is_empty() {
        return None;
    }
    if kind == "prompt" {
        return Some(request_doc_id);
    }
    if let Some(doc) = folded_request_doc_id(kind) {
        return Some(doc);
    }
    None
}

pub fn output_segment_create_variables(
    segment: &OutputSegment,
) -> Result<Value, CanonicalRowError> {
    let mut input = serde_json::to_value(segment).map_err(|source| CanonicalRowError::Encode {
        collection: "AgentOutputSegment",
        source,
    })?;
    if let Some(object) = input.as_object_mut() {
        object.insert(
            "source_key".to_owned(),
            Value::String(segment.source.canonical_key()),
        );
        object.insert("is_close".to_owned(), Value::Bool(segment.close.is_some()));
    }
    Ok(Value::Object(serde_json::Map::from_iter([(
        "input".to_owned(),
        input,
    )])))
}

pub fn transcript_message_create_variables(
    message: &TranscriptMessage,
) -> Result<Value, CanonicalRowError> {
    let mut input = serde_json::to_value(message).map_err(|source| CanonicalRowError::Encode {
        collection: "AgentMessage",
        source,
    })?;
    if let Some(compact) =
        super::storage::encode_blocks(&message.blocks).map_err(CanonicalRowError::Blocks)?
    {
        input["blocks"] = compact;
    }
    Ok(Value::Object(serde_json::Map::from_iter([(
        "input".to_owned(),
        input,
    )])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal_only_segment_row() -> serde_json::Value {
        serde_json::json!({
            "_docID": "seg-1",
            "node_did": "agent",
            "session_id": "session",
            "request_doc_id": "request",
            "source": {"kind": "authored", "key": "prompt"},
            "writer": {"kind": "request_execution", "execution_generation": "gen-1"},
            "close": {"kind": "retracted"},
            "created_at": "2026-09-09T22:30:00Z"
        })
    }

    fn transcript_message_row() -> serde_json::Value {
        serde_json::json!({
            "_docID": "msg-1",
            "message_key": "key",
            "session_id": "session",
            "node_did": "agent",
            "publication": {"kind": "fork", "origin_message_doc_id": "origin"},
            "outcome": "complete",
            "sequence": 3,
            "role": "assistant",
            "blocks": [
                {"type": "text", "text": {
                    "output": {"close_doc_id": "close-1", "stream": 0},
                    "presentation": {"kind": "full"}
                }}
            ],
            "created_at": "2026-09-09T22:30:00Z"
        })
    }

    #[test]
    fn request_scope_drops_malformed_foreign_payloads_before_decoding() {
        let accepted = terminal_only_segment_row();
        let mut rows = vec![accepted.clone()];
        for (field, value) in [
            ("node_did", "foreign"),
            ("requester_did", "foreign"),
            ("session_id", "foreign"),
        ] {
            let mut row = accepted.clone();
            row[field] = serde_json::json!(value);
            row["source"] = serde_json::json!("malformed");
            rows.push(row);
        }
        let decoded =
            decode_scoped_request_output_segments(&rows, "agent", Some("session"), None).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            serde_json::to_value(&decoded[0].segment).unwrap(),
            serde_json::to_value(decode_output_segment_row(&accepted).unwrap().segment).unwrap()
        );
        let mut malformed = accepted;
        malformed["source"] = serde_json::json!("malformed");
        assert!(decode_scoped_request_output_segments(
            &[malformed],
            "agent",
            Some("session"),
            None
        )
        .is_err());
    }

    #[test]
    fn request_facts_use_request_indexes_and_drop_foreign_rows_before_decode() {
        let query = request_output_facts_query(RequestOutputScope {
            node_did: "agent",
            session_id: "session",
            request_doc_id: "request",
        });
        for collection in ["AgentOutputSegment", "AgentMessage"] {
            assert!(
                query.contains(&format!(
                    r#"{collection}(filter: {{ request_doc_id: {{ _eq: "request" }}, filed_under: {{ node_did: {{ _eq: "agent" }}, session_id: {{ _eq: "session" }} }} }})"#
                )),
                "{query}"
            );
        }

        let accepted_message = serde_json::json!({
            "_docID": "message-1",
            "message_key": "key",
            "session_id": "session",
            "node_did": "agent",
            "request_doc_id": "request",
            "publication": {"kind": "request_execution", "execution_generation": "gen-1"},
            "outcome": "complete",
            "sequence": 3,
            "role": "assistant",
            "blocks": [],
            "created_at": "2026-09-09T22:30:00Z"
        });
        let mut message_rows = vec![accepted_message.clone()];
        for (field, value) in [
            ("node_did", "foreign"),
            ("requester_did", "foreign"),
            ("session_id", "foreign"),
        ] {
            let mut row = accepted_message.clone();
            row[field] = serde_json::json!(value);
            row["publication"] = serde_json::json!("malformed");
            message_rows.push(row);
        }
        let decoded = decode_scoped_canonical_rows(
            &message_rows,
            "agent",
            Some("session"),
            None,
            decode_transcript_message_row,
        )
        .unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].doc_id, "message-1");
        assert_eq!(decoded[0].message.sequence, 3);
    }

    #[test]
    fn hydration_request_scope_keeps_other_sessions_and_exact_requester() {
        let mut row = terminal_only_segment_row();
        row["requester_did"] = serde_json::json!("requester");
        assert_eq!(
            decode_scoped_request_output_segments(&[row.clone()], "agent", None, Some("requester"))
                .unwrap()
                .len(),
            1
        );
        assert!(decode_scoped_request_output_segments(
            &[row.clone()],
            "agent",
            Some("other-session"),
            Some("requester")
        )
        .unwrap()
        .is_empty());
        assert!(
            decode_scoped_request_output_segments(&[row], "agent", None, None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn segment_row_rejects_absent_blank_and_unknown_fields() {
        let mut row = terminal_only_segment_row();
        row.as_object_mut().unwrap().remove("_docID");
        assert!(decode_output_segment_row(&row).is_err());

        row["_docID"] = serde_json::json!("   ");
        assert!(decode_output_segment_row(&row).is_err());

        row["_docID"] = serde_json::json!("seg-1");
        row["retired_field"] = serde_json::json!(true);
        assert!(decode_output_segment_row(&row).is_err());
    }

    #[test]
    fn message_row_accepts_defra_null_for_empty_blocks() {
        let mut row = transcript_message_row();
        row["blocks"] = serde_json::Value::Null;
        let decoded = decode_transcript_message_row(&row).unwrap();
        assert!(decoded.message.blocks.is_empty());
    }

    #[test]
    fn message_row_rejects_absent_blank_and_unknown_fields() {
        let mut row = transcript_message_row();
        row.as_object_mut().unwrap().remove("_docID");
        assert!(decode_transcript_message_row(&row).is_err());

        row["_docID"] = serde_json::json!("  ");
        assert!(decode_transcript_message_row(&row).is_err());

        row["_docID"] = serde_json::json!("msg-1");
        row["content"] = serde_json::json!("retired serialized native message");
        assert!(decode_transcript_message_row(&row).is_err());
    }

    fn closed_segment_no_streams() -> crate::output::OutputSegment {
        crate::output::OutputSegment {
            node_did: "agent".into(),
            requester_did: None,
            session_id: "session".into(),
            request_doc_id: "request".into(),
            source: crate::output::OutputSource::Authored {
                key: "prompt".into(),
            },
            writer: crate::output::OutputWriter::RequestExecution {
                execution_generation: "gen-1".into(),
            },
            ordinal: None,
            runs: Vec::new(),
            stream_bytes_after: None,
            payload: String::new(),
            close: Some(crate::output::SourceClose::Closed {
                outcome: crate::output::OutputOutcome::Complete,
                segments: 0,
                stream_bytes: Vec::new(),
            }),
            created_at: "2026-09-09T22:30:00Z".into(),
        }
    }

    #[test]
    fn segment_create_variables_preserve_json_empty_arrays() {
        let variables = output_segment_create_variables(&closed_segment_no_streams()).unwrap();
        let input = variables.get("input").unwrap();
        assert_eq!(input["close"]["stream_bytes"], serde_json::json!([]));
        assert!(input["close"]["stream_bytes"].is_array());
        assert!(input["runs"].is_null(), "empty runs skip-serialize");
        assert_eq!(input["source_key"], serde_json::json!("authored:prompt"));
        assert_eq!(input["is_close"], serde_json::json!(true));
    }

    #[test]
    fn message_create_variables_preserve_unicode_payloads() {
        let mut message = decode_transcript_message_row(&transcript_message_row())
            .unwrap()
            .message;
        let unicode = "héllo 🌍 中文";
        message.blocks = vec![crate::output::MessageBlock::Text {
            text: crate::output::PresentedPayload {
                output: crate::output::PayloadRef {
                    close_doc_id: "close-1".into(),
                    stream: 0,
                },
                presentation: crate::output::PayloadPresentation::Composed {
                    parts: vec![crate::output::PresentationPart::Literal {
                        text: unicode.into(),
                    }],
                },
            },
        }];
        let variables = transcript_message_create_variables(&message).unwrap();
        let input = variables.get("input").unwrap();
        let literal = &input["blocks"][0]["text"]["presentation"]["parts"][0]["text"];
        assert_eq!(literal.as_str().unwrap(), unicode);
        assert_eq!(
            literal.as_str().unwrap().len(),
            18,
            "UTF-8 byte length preserved"
        );
        assert_eq!(literal.as_str().unwrap().chars().count(), 10);
        assert!(CREATE_AGENT_MESSAGE_MUTATION.contains("$input: AgentMessageMutationInputArg!"));
        assert!(CREATE_AGENT_MESSAGE_MUTATION.contains("create_AgentMessage(input: $input)"));
    }

    #[test]
    fn message_create_variables_preserve_arbitrary_additional_params_keys() {
        let mut message = decode_transcript_message_row(&transcript_message_row())
            .unwrap()
            .message;
        message.blocks = vec![crate::output::MessageBlock::ToolCall {
            tool_call_doc_id: "call-1".into(),
            id: "id-1".into(),
            call_id: None,
            name: "bash".into(),
            arguments: crate::output::PayloadRef {
                close_doc_id: "close-1".into(),
                stream: 0,
            },
            signature: None,
            additional_params: Some(serde_json::json!({
                "": "empty key",
                "key with spaces": 1,
                "$weird/\\\"key\\\"": [true, null],
                "nested": {"ünïcode": "🌍"}
            })),
        }];
        let variables = transcript_message_create_variables(&message).unwrap();
        let params = &variables["input"]["blocks"][0]["additional_params"];
        let params = params.as_object().unwrap();
        assert_eq!(params.len(), 4);
        assert_eq!(params.get("").unwrap(), "empty key");
        assert_eq!(params.get("key with spaces").unwrap(), 1);
        assert_eq!(
            params.get("$weird/\\\"key\\\"").unwrap(),
            &serde_json::json!([true, null])
        );
        assert_eq!(params.get("nested").unwrap()["ünïcode"], "🌍");
    }
}
