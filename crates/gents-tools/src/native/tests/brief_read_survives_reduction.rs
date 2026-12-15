use gents_loop::compaction::reduction_view;
use gents_loop::provider_input::ProviderInputProfile;
use gents_loop::tool::Tool;
use gents_protocol::message::{
    AssistantContent, Message, Text, ToolCall, ToolFunction, ToolResult, ToolResultContent,
    UserContent,
};

use super::*;

const BRIEF: &str = "# Coder brief\n\n\
Workspace: /Users/coder/src/gents-coder-4694\n\
Build with `make build PROFILE=fast-dev` and test with `make gate-run JOB=test:session`.\n\
Node: did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK\n\
Requester: did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH\n\
Read crates/gents-loop/src/compaction_history.rs before editing.\n";

fn read_call(id: &str, path: &str) -> Message {
    Message::Assistant {
        request_id: None,
        id: None,
        content: vec![AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: id.into(),
            call_id: Some(id.into()),
            function: ToolFunction {
                name: "read".into(),
                arguments: serde_json::json!({ "path": path }),
            },
            signature: None,
            additional_params: None,
        })],
    }
}

fn read_result(id: &str, text: &str) -> Message {
    Message::User {
        content: vec![UserContent::ToolResult(ToolResult {
            id: id.into(),
            call_id: Some(id.into()),
            content: vec![ToolResultContent::Text(Text { text: text.into() })],
        })],
    }
}

fn result_text(message: &Message) -> &str {
    let Message::User { content } = message else {
        panic!("expected a tool result message, got {message:?}");
    };
    let [UserContent::ToolResult(result)] = content.as_slice() else {
        panic!("expected one tool result, got {content:?}");
    };
    let [ToolResultContent::Text(text)] = result.content.as_slice() else {
        panic!("expected one text block, got {:?}", result.content);
    };
    &text.text
}

#[nuclei::test]
async fn a_brief_read_through_the_read_tool_reaches_the_model_after_a_reduction() {
    let root = temp_root("gents-brief-read");
    let brief = root.join("brief.md");
    std::fs::write(&brief, BRIEF).unwrap();
    let context = ToolContext::new(root.clone(), false).unwrap();
    let envelope = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
        None,
        nuclei::sync::CancellationToken::new(),
    )
    .call();
    let output = Tool::call(
        &ReadFileTool::new(context, DEFAULT_MAX_FILE_CHARS),
        ReadFileArgs {
            path: brief.to_str().unwrap().into(),
            start_line: None,
            end_line: None,
            max_chars: None,
            raw_json: true,
        },
        &envelope,
    )
    .await
    .unwrap();
    for line in BRIEF.lines().filter(|line| !line.is_empty()) {
        assert!(output.contains(line), "read output lost {line:?}: {output}");
    }

    let path = brief.to_str().unwrap();
    let (view, _, receipts) = reduction_view(
        ProviderInputProfile::OpenAiChatCompletions,
        vec![
            Message::user("Read your brief."),
            read_call("answered", path),
            read_result("answered", &output),
            read_call("unread", path),
            read_result("unread", &output),
        ],
    );

    assert_eq!(result_text(&view[4]), output);
    let answered = result_text(&view[2]);
    assert!(
        answered.starts_with("[tool: read(")
            && answered.contains("full output: sessions")
            && answered.contains("\"call_id\":\"answered\""),
        "an answered read is stubbed with its recovery call: {answered}"
    );
    assert_eq!(
        receipts
            .iter()
            .map(|receipt| receipt.result_key.as_str())
            .collect::<Vec<_>>(),
        ["answered"]
    );
}
