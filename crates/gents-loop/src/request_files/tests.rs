use std::sync::atomic::Ordering;

use bytes::Bytes;
use gents_protocol::message::{ToolResultContent, UserContent};
use gents_protocol::request_input::{AttachmentFile, RequestAttachment};
use serde_json::json;

use super::*;
use crate::backend_provider::BackendProviderKind;
use crate::claude_messages_body::ReplayWire;
use crate::loop_stream::{build_request, LoopConfig};
use crate::openai_wire::OpenAiWireApi;
use crate::provider::error::StreamingError;
use crate::provider::http::{Request, Transport};
use crate::provider_call::ProviderCall;
use crate::provider_input::replay_frontier::flatten;
use crate::provider_input::{ProviderInputCounter, ProviderInputProfile};
use crate::rendered_request::scope::{arm, test_scope, CaptureScopeKind};
use crate::rendered_request::transport::RenderedRequestCapturingHttpClient;
use crate::test_support::counting_transport::CountingInner;
use crate::test_support::doubles::{empty_trace, test_capture_context, StoredFiles};

const WIRES: [(BackendProviderKind, OpenAiWireApi, &str); 4] = [
    (
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::ChatCompletions,
        "/v1/chat/completions",
    ),
    (
        BackendProviderKind::OpenRouter,
        OpenAiWireApi::ChatCompletions,
        "/v1/chat/completions",
    ),
    (
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        "/v1/responses",
    ),
    (
        BackendProviderKind::AnthropicApiKey,
        OpenAiWireApi::ChatCompletions,
        "/v1/messages",
    ),
];

fn attachment(name: &str, media_type: &str, bytes: &[u8]) -> RequestAttachment {
    use base64::Engine;
    RequestAttachment {
        name: name.into(),
        media_type: media_type.into(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

fn image() -> RequestAttachment {
    attachment("shot.png", "image/png", b"\x89PNG\r\n\x1a\nthe pixels")
}

fn pdf() -> RequestAttachment {
    attachment("report.pdf", "application/pdf", b"%PDF-1.7 the pages")
}

fn text() -> RequestAttachment {
    attachment(
        "notes \"v2\".txt",
        "text/plain",
        "première\n\"ligne\"".as_bytes(),
    )
}

fn stored(attachments: &[RequestAttachment]) -> Vec<AttachmentFile> {
    attachments
        .iter()
        .map(|attachment| attachment.clone().freeze().unwrap())
        .collect()
}

/// Every file `wire` takes: Chat Completions refuses a PDF.
fn accepted(provider: BackendProviderKind, wire: OpenAiWireApi) -> Vec<RequestAttachment> {
    let mut attachments = vec![image(), text()];
    if ProviderInputProfile::resolve(provider, wire) != ProviderInputProfile::OpenAiChatCompletions
    {
        attachments.push(pdf());
    }
    attachments
}

fn inline(attachments: &[RequestAttachment]) -> Message {
    let files = attachments.iter().map(RequestAttachment::to_content);
    Message::User {
        content: [UserContent::text("look")]
            .into_iter()
            .chain(files)
            .collect(),
    }
}

fn named(files: &[AttachmentFile]) -> Message {
    let files = files.iter().map(|file| file.reference().to_content());
    Message::User {
        content: [UserContent::text("look")]
            .into_iter()
            .chain(files)
            .collect(),
    }
}

fn config(
    provider: BackendProviderKind,
    wire: OpenAiWireApi,
    files: Option<Arc<RequestFiles>>,
) -> LoopConfig {
    let mut config = crate::test_support::owned_loop::test_loop_config();
    config.provider_input_counter =
        Arc::new(ProviderInputCounter::new(provider, wire, "test-model"));
    config.provider_call.files = files;
    config
}

async fn body(config: &LoopConfig, history: &[Message]) -> Result<Value, StreamingError> {
    let request = build_request(Message::user("and now?"), history, &[], &[], config).await?;
    Ok(config
        .provider_input_counter
        .project_body(&request)
        .unwrap())
}

#[nuclei::test]
async fn a_history_without_files_never_reads() {
    let history = [
        Message::user("gents-attachment:af1349b9:1"),
        Message::assistant("answer"),
        inline(&[image(), text()]),
        Message::User {
            content: vec![UserContent::tool_result(
                "call",
                vec![ToolResultContent::text("output")],
            )],
        },
    ];
    let source = StoredFiles::new(Vec::new());
    let files = RequestFiles::new(source.clone());
    let mut restored = history.clone();
    files.restore(&mut restored).await.unwrap();
    assert_eq!(restored, history);

    let files = Arc::new(files);
    for (provider, wire, _) in WIRES {
        let mut with_source = body(&config(provider, wire, Some(files.clone())), &history)
            .await
            .unwrap();
        files.name_known(&mut with_source);
        let without = body(&config(provider, wire, None), &history).await.unwrap();
        assert_eq!(with_source.to_string(), without.to_string());
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
}

#[nuclei::test]
async fn each_file_is_read_once_per_request() {
    let attachments = [image(), pdf()];
    let frozen = stored(&attachments);
    let source = StoredFiles::new(stored(&attachments));
    let files = RequestFiles::new(source.clone());
    let twice = [frozen[0].clone(), frozen[0].clone()];
    for _ in 0..2 {
        let mut messages = [named(&twice), named(&frozen)];
        files.restore(&mut messages).await.unwrap();
        assert_eq!(
            messages,
            [inline(&[image(), image()]), inline(&attachments)]
        );
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
}

#[nuclei::test]
async fn a_restored_message_equals_the_inline_one() {
    let attachments = [image(), pdf(), text()];
    let files = RequestFiles::new(StoredFiles::new(stored(&attachments)));
    let mut messages = [named(&stored(&attachments))];
    files.restore(&mut messages).await.unwrap();
    assert_eq!(messages, [inline(&attachments)]);

    for (provider, wire, _) in WIRES {
        let attachments = accepted(provider, wire);
        let files = RequestFiles::new(StoredFiles::new(stored(&attachments)));
        let restored = body(
            &config(provider, wire, Some(Arc::new(files))),
            &[named(&stored(&attachments))],
        )
        .await
        .unwrap()
        .to_string();
        let sent = body(&config(provider, wire, None), &[inline(&attachments)])
            .await
            .unwrap()
            .to_string();
        assert_eq!(restored, sent);
        assert!(sent.contains(&image().data));
        let header = json!("Attached file \"notes \\\"v2\\\".txt\":\n\npremière\n\"ligne\"");
        assert!(sent.contains(&header.to_string()), "{sent}");
    }
}

#[nuclei::test]
async fn a_reference_without_a_source_is_an_error() {
    for attachment in [image(), pdf(), text()] {
        for (provider, wire, _) in WIRES {
            let history = [named(&stored(std::slice::from_ref(&attachment)))];
            let error = body(&config(provider, wire, None), &history)
                .await
                .unwrap_err();
            assert!(
                matches!(
                    gents_protocol::error_chain::find_source::<AttachmentReadError>(&error),
                    Some(AttachmentReadError::NoSource)
                ),
                "{error:?}"
            );
        }
    }
}

#[nuclei::test]
async fn a_record_names_known_files_and_keeps_look_alikes() {
    let known = stored(&[image()]).remove(0);
    let files = RequestFiles::new(StoredFiles::new(vec![known.clone()]));
    files
        .restore(&mut [named(std::slice::from_ref(&known))])
        .await
        .unwrap();
    let data = known.data();
    let look_alike = data.replace('a', "b");
    assert_ne!(look_alike, data);
    let record = |file: &str| {
        let blocks = |file: &str| {
            json!([
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": file}},
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": file}},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{file}"), "detail": "auto"}},
                {"type": "input_image", "image_url": format!("data:image/png;base64,{file}"), "detail": "auto"},
                {"type": "file", "file": {"filename": "document.pdf", "file_data": format!("data:application/pdf;base64,{file}")}},
                {"type": "input_file", "filename": "document.pdf", "file_data": format!("data:application/pdf;base64,{file}")},
            ])
        };
        let mut content = blocks(file).as_array().unwrap().clone();
        content.extend(blocks(&look_alike).as_array().unwrap().clone());
        content.extend([
            json!({"type": "text", "text": data}),
            json!({"type": "image", "source": {"type": "base64", "data": format!("{data}{data}")}}),
            json!({"type": "tool_result", "tool_use_id": "call", "content": blocks(data)}),
        ]);
        let conversation = json!([
            {"role": "user", "content": data},
            {"role": "user", "content": content},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "call", "name": "show", "input": {"type": "image", "data": data}},
            ]},
            {"role": "tool", "tool_call_id": "call", "content": blocks(data)},
            {"type": "function_call", "arguments": data},
            {"type": "function_call_output", "call_id": "call", "output": data},
        ]);
        json!({"messages": conversation, "input": conversation, "instructions": data})
    };
    let mut body = record(data);
    files.name_known(&mut body);
    assert_eq!(body, record(&known.reference().key().url()));
}

#[nuclei::test]
async fn the_record_equals_the_live_body_after_naming() {
    for (provider, wire, path) in WIRES {
        let attachments = accepted(provider, wire);
        let files = Arc::new(RequestFiles::new(StoredFiles::new(stored(&attachments))));
        let config = config(provider, wire, Some(files.clone()));
        let mut live = body(&config, &[named(&stored(&attachments))])
            .await
            .unwrap();

        let records = Arc::new(Mutex::new(Vec::new()));
        let seen = records.clone();
        let call = ProviderCall {
            capture: Some(test_scope(
                test_capture_context(),
                Arc::new(move |rendered| {
                    seen.lock().unwrap().push(rendered.request_json);
                    Box::pin(async { Ok(()) })
                }),
            )),
            ..config.provider_call.clone()
        };
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            0,
            0,
            empty_trace(),
        )
        .unwrap();
        let provider_side = CountingInner::default();
        let request = Request::builder()
            .uri(format!("https://provider.test{path}"))
            .body(Bytes::from(live.to_string()))
            .unwrap();
        Transport::send_streaming(
            &RenderedRequestCapturingHttpClient::new(provider_side.clone()),
            &call,
            request,
        )
        .await
        .unwrap();

        assert_eq!(provider_side.bodies(), std::slice::from_ref(&live));
        let record = records.lock().unwrap().remove(0);
        let text = record.to_string();
        for file in stored(&attachments) {
            let is_text = file.reference().media_type == "text/plain";
            assert!(!text.contains(file.data()), "{text}");
            assert_eq!(text.contains(&file.reference().key().url()), !is_text);
        }
        files.name_known(&mut live);
        assert_eq!(record, live);
        let replayed = match path {
            "/v1/messages" => ReplayWire::ClaudeMessages,
            "/v1/responses" => ReplayWire::Responses,
            _ => continue,
        };
        assert_eq!(
            flatten(&record, replayed).unwrap(),
            flatten(&live, replayed).unwrap()
        );
    }
}
