use gents_protocol::message::{DocumentSourceKind, Message, UserContent};
use gents_protocol::request_input::RequestInput;

/// The authored message of `input` with the bytes of its files put back.
fn restored(input: &RequestInput, data: &[String], text: &str) -> Message {
    let mut message = input.authored_message(text).unwrap();
    let mut data = data.iter();
    for (_, _, source) in crate::request_files::references(&mut message) {
        *source = DocumentSourceKind::Base64(data.next().unwrap().clone());
    }
    assert!(data.next().is_none(), "a file was not named in the message");
    message
}

fn chat_attachments_supported(name: &str, authored: &Message) -> bool {
    let request =
        crate::provider::completion::CompletionRequest::from_messages(vec![authored.clone()]);
    match crate::openai_chat_wire::request_body(
        "model",
        &request,
        None,
        crate::openai_chat_wire::ChatDestination::Compatible,
    ) {
        Ok(_) => true,
        Err(crate::provider::wire::WireError::ChatCompletionsPdf) => false,
        Err(error) => panic!("{name}: Chat Completions refused: {error}"),
    }
}

fn attachment_part(name: &str, part: UserContent) -> serde_json::Value {
    let UserContent::Text(text) = part else {
        return serde_json::to_value(part).unwrap();
    };
    use base64::Engine;
    let (header, body) = text
        .text
        .split_once("\n\n")
        .unwrap_or_else(|| panic!("{name}: text attachment has no header"));
    serde_json::json!({
        "type": "text",
        "prefix": format!("{header}\n\n"),
        "encoded_text": base64::engine::general_purpose::STANDARD.encode(body),
    })
}

fn claude_attachment_parts(
    name: &str,
    provider: &Message,
    attachments: usize,
) -> serde_json::Value {
    let request =
        crate::provider::completion::CompletionRequest::from_messages(vec![provider.clone()]);
    let body = crate::claude_messages_body::build_messages_body("claude-sonnet-5", &request)
        .unwrap_or_else(|error| panic!("{name}: Claude body refused: {error}"));
    let blocks: Vec<&serde_json::Value> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().unwrap())
        .collect();
    serde_json::Value::Array(
        blocks[blocks.len().saturating_sub(attachments)..]
            .iter()
            .map(|block| {
                let mut block = (*block).clone();
                block.as_object_mut().unwrap().remove("cache_control");
                match block["text"].as_str() {
                    Some(text) => attachment_part(name, UserContent::text(text)),
                    None => block,
                }
            })
            .collect(),
    )
}

#[test]
fn accepted_inputs_cross_the_provider_boundary_as_the_model_formats_them() {
    gents_lean_vocab::families::request_input_contracts_provider::replay(|case| {
        let input: RequestInput = gents_lean_vocab::production_request_input(&case.input);
        let native = restored(&input, &case.attachment_data, &case.authored_text);
        let chat_attachments_supported = chat_attachments_supported(&case.name, &native);
        let provider = crate::provider_input::captured_context_for_provider(native)
            .unwrap_or_else(|error| panic!("{}: provider refused: {error}", case.name));
        let claude_attachment_parts =
            claude_attachment_parts(&case.name, &provider, input.attachments.len());
        let Message::User { content } = provider else {
            panic!("{}: provider changed the role", case.name)
        };
        let prose = content.len() - input.attachments.len();
        let mut parts = content.into_iter();
        let provider_parts = parts
            .by_ref()
            .take(prose)
            .filter_map(|part| match part {
                UserContent::Text(text) => Some(text.text),
                _ => None,
            })
            .collect();
        gents_lean_vocab::families::request_input_contracts_provider::ProviderParts {
            chat_attachments_supported,
            provider_parts,
            attachment_parts: gents_lean_vocab::family::Json(serde_json::Value::Array(
                parts
                    .map(|part| attachment_part(&case.name, part))
                    .collect(),
            )),
            claude_attachment_parts: gents_lean_vocab::family::Json(claude_attachment_parts),
        }
    });
}

#[test]
fn refused_inputs_do_not_cross_the_provider_boundary() {
    gents_lean_vocab::families::request_input_contracts_provider_refusal::replay(|case| {
        let input: RequestInput = gents_lean_vocab::production_request_input(&case.input);
        let native = restored(&input, &case.attachment_data, &case.authored_text);
        gents_lean_vocab::families::request_input_contracts_provider_refusal::ProviderRefused {
            chat_attachments_supported: chat_attachments_supported(&case.name, &native),
            provider_accepted: crate::provider_input::captured_context_for_provider(native).is_ok(),
        }
    });
}

#[test]
fn an_estimate_is_the_same_for_a_file_and_its_reference() {
    use crate::backend_provider::BackendProviderKind;
    use crate::openai_wire::OpenAiWireApi;
    use crate::provider_input::{stand_in, ProviderInputCounter};
    use base64::Engine;
    use gents_protocol::request_input::RequestAttachment;
    for (media_type, size) in [
        ("image/png", 60_000),
        ("application/pdf", 60_001),
        ("text/plain", 60_002),
    ] {
        let file = RequestAttachment {
            name: "file".into(),
            media_type: media_type.into(),
            data: base64::engine::general_purpose::STANDARD.encode("y".repeat(size)),
        };
        let message = |part| Message::User {
            content: vec![UserContent::text("look"), part],
        };
        let inline = message(file.to_content());
        let named = message(file.freeze().unwrap().reference().to_content());
        let length = |message: &Message| serde_json::to_vec(message).unwrap().len();
        assert_eq!(length(&stand_in(&named)), length(&inline));
        assert!(length(&named) < 1_000);
        assert!(matches!(
            stand_in(&inline),
            std::borrow::Cow::Borrowed(message) if std::ptr::eq(message, &inline)
        ));
        for (provider, wire) in [
            (
                BackendProviderKind::OpenAiCompatible,
                OpenAiWireApi::ChatCompletions,
            ),
            (
                BackendProviderKind::OpenAiCompatible,
                OpenAiWireApi::Responses,
            ),
            (
                BackendProviderKind::AnthropicApiKey,
                OpenAiWireApi::ChatCompletions,
            ),
        ] {
            let counter = ProviderInputCounter::new(provider, wire, "model");
            let estimate = |message: &Message| {
                counter
                    .estimate_message_request(&[Message::user("before"), message.clone()])
                    .unwrap()
            };
            assert_eq!(
                estimate(&named),
                estimate(&inline),
                "{media_type} {provider:?} {wire:?}"
            );
        }
    }
}

#[test]
fn a_reference_claiming_any_size_is_estimated() {
    use base64::Engine;
    let file = gents_protocol::request_input::RequestAttachment {
        name: "file".into(),
        media_type: "application/pdf".into(),
        data: base64::engine::general_purpose::STANDARD.encode("y"),
    };
    let mut reference = file.freeze().unwrap().reference().clone();
    reference.size = 9_223_372_036_854_775_808;
    let named = Message::User {
        content: vec![reference.to_content()],
    };
    assert!(matches!(
        crate::provider_input::stand_in(&named),
        std::borrow::Cow::Owned(_)
    ));
}

/// The provider's body escapes each quote and line break of a text file, which
/// its size does not tell.
#[test]
fn the_estimate_of_a_text_file_leaves_out_only_its_escapes() {
    use crate::backend_provider::BackendProviderKind;
    use crate::openai_wire::OpenAiWireApi;
    use crate::provider_input::ProviderInputCounter;
    use base64::Engine;
    use gents_protocol::request_input::RequestAttachment;
    for row in [
        "\"Ada Lovelace\",\"London\",\"1815-12-10\"\n",
        "{\"name\": \"Ada Lovelace\", \"city\": \"London\", \"born\": 1815}\n",
        "Plain prose without a quote, forty letters.\n",
    ] {
        let text = row.repeat(60_000 / row.len());
        let file = RequestAttachment {
            name: "table.csv".into(),
            media_type: "text/plain".into(),
            data: base64::engine::general_purpose::STANDARD.encode(text),
        };
        let counter = ProviderInputCounter::new(
            BackendProviderKind::OpenAiCompatible,
            OpenAiWireApi::Responses,
            "model",
        );
        let estimate = |part| {
            counter
                .estimate_message_request(&[Message::User {
                    content: vec![UserContent::text("look"), part],
                }])
                .unwrap()
        };
        let inline = estimate(file.to_content());
        let named = estimate(file.freeze().unwrap().reference().to_content());
        assert!(
            named <= inline && inline <= named + named / 4,
            "{row:?}: {named} for the reference, {inline} for the file"
        );
    }
}

#[test]
fn chat_reasoning_wire_field_follows_the_lean_model() {
    use crate::openai_wire::OpenAiWireApi;
    use crate::provider_input::{BackendProviderKind, ProviderInputCounter};
    use gents_protocol::message::{AssistantContent, Reasoning, ToolCall, ToolFunction};
    let request = crate::provider::completion::CompletionRequest::from_messages(vec![
        Message::user("Check the session."),
        Message::Assistant {
            id: None,
            request_id: None,
            content: vec![
                AssistantContent::Reasoning(Reasoning::new("tool reasoning")),
                AssistantContent::ToolCall(ToolCall::new(
                    "call".into(),
                    ToolFunction::new("sessions".into(), serde_json::json!({"argv": ["list"]})),
                )),
            ],
        },
    ]);
    gents_lean_vocab::families::prompt_assembly_plaintext_replay_field_name::replay(|input| {
        let provider = BackendProviderKind::parse_optional(Some(&input.provider)).unwrap();
        let api = OpenAiWireApi::parse_optional(Some(&input.api))
            .unwrap()
            .unwrap();
        let field = ProviderInputCounter::new(provider, api, "test-model")
            .with_plaintext_reasoning_replay(true)
            .chat_reasoning_field()?;
        let body = crate::openai_chat_wire::request_body(
            "test-model",
            &request,
            Some(field),
            crate::openai_chat_wire::ChatDestination::Compatible,
        )
        .unwrap();
        let assistant = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "assistant")
            .unwrap();
        ["reasoning", "reasoning_content"]
            .into_iter()
            .find(|field| assistant[*field] == "tool reasoning")
            .map(str::to_owned)
    });
}
