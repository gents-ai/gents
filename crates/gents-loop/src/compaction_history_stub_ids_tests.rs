//! Dispatch receipt IDs in provider history stubs: Lean conformance replay
//! for stub-ID extraction plus pinned wire text and strict-floor margins.

use super::*;
use gents_protocol::message::ToolFunction;

const CALL_NEW: &str = "toolu_01X8pGjKeZYPLjd7fsEK1Hye";
const CALL_MESSAGE: &str = "toolu_01Z1rJmNgAPRLlf9huGM3Jga";
const CALL_OTHER: &str = "toolu_01Y9qHkLfZMQKke8gtFL2Ifz";
const SID: &str = "86a46b8e-01f1-45da-93a0-ce4ffcbd8f74";
const RID: &str = "24589644-a586-4ce7-9a5e-89a96d0004b1";
const SID_B: &str = "361a59f2-7830-40a8-9f61-3949f16b1c7b";
const RID_B: &str = "4c00ad5b-6117-455f-8dbe-6631df6365d2";
const DOC: &str = "bae-3e9863f5-6e95-53a4-a25c-b56317444ad5";

fn call(id: &str, name: &str) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall {
        id: id.into(),
        call_id: Some(id.into()),
        function: ToolFunction {
            name: name.into(),
            arguments: serde_json::json!({"argv": ["new", "worker"]}),
        },
        raw_arguments: None,
        signature: None,
        additional_params: None,
    })
}

fn assistant(calls: Vec<AssistantContent>) -> Message {
    Message::Assistant {
        id: None,
        request_id: None,
        content: calls,
    }
}

fn tool_result(id: &str, text: &str) -> ToolResult {
    ToolResult {
        id: id.into(),
        call_id: Some(id.into()),
        content: vec![ToolResultContent::Text(Text { text: text.into() })],
    }
}

fn results(items: Vec<ToolResult>) -> Message {
    Message::User {
        content: items.into_iter().map(UserContent::ToolResult).collect(),
    }
}

fn one_call(call_id: &str, name: &str, text: &str) -> Vec<Message> {
    vec![
        assistant(vec![call(call_id, name)]),
        results(vec![tool_result(call_id, text)]),
    ]
}

fn texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| match message {
            Message::User { content } => content
                .iter()
                .filter_map(|item| match item {
                    UserContent::ToolResult(result) => single_text(result).map(str::to_owned),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

fn stripped_texts(messages: Vec<Message>) -> Vec<String> {
    texts(&strip_tool_results(messages).0)
}

fn agent_new_receipt(call_id: &str, session_id: &str, request_id: &str) -> String {
    format!(
        r#"{{"ok":true,"session_id":"{session_id}","request_id":"{request_id}","request_doc_id":"{DOC}","tool_call_id":"{call_id}","await_mode":"background","status":"running"}}"#
    )
}

fn agent_message_receipt(call_id: &str, session_id: &str, request_id: &str) -> String {
    format!(
        r#"{{"ok":true,"session_id":"{session_id}","request_id":"{request_id}","request_doc_id":"{DOC}","tool_call_id":"{call_id}","delivery":"queue","await_mode":"background","status":"running"}}"#
    )
}

fn padded_receipt(call_id: &str, session_id: &str, request_id: &str, bytes: usize) -> String {
    let frame = |pad: &str| {
        format!(
            r#"{{"ok":true,"session_id":"{session_id}","request_id":"{request_id}","tool_call_id":"{call_id}","status":"running","pad":"{pad}"}}"#
        )
    };
    let pad = bytes
        .checked_sub(frame("").len())
        .expect("the padded receipt fits its frame");
    let body = frame(&"x".repeat(pad));
    assert_eq!(body.len(), bytes);
    body
}

fn id_stub(call_id: &str, session_id: &str, request_id: &str, bytes: usize) -> String {
    format!(
        r#"[tool: agent, call_id: {call_id}, session_id: {session_id}, request_id: {request_id}, {bytes} bytes, pruned for context — full output: sessions {{"argv":["output"],"options":{{"call_id":"{call_id}"}}}}]"#
    )
}

#[test]
fn stub_ids_after_call_id_conforms_to_lean() {
    use gents_lean_vocab::families::receipt_stub_ids_stub_ids_after_call_id_cases::StubIdPair;
    gents_lean_vocab::families::receipt_stub_ids_stub_ids_after_call_id_cases::replay(|i| {
        let stub = format!("[tool: {}, 5 bytes — full output: sessions {{}}]", i.head);
        let parsed = parse_stub(&tool_result(&i.call_id, &stub)).expect("stub-shaped input parses");
        assert_eq!(parsed.byte_count, 5);
        assert!(!parsed.truncated);

        // Stripping any stub-shaped text once and twice is idempotent and never
        // reports a stub as a fresh stripping receipt.
        let (once, _, first_receipts) = strip_tool_results(one_call(&i.call_id, "x", &stub));
        let (twice, _, second_receipts) = strip_tool_results(once.clone());
        assert_eq!(texts(&once), texts(&twice));
        assert!(first_receipts.is_empty());
        assert!(second_receipts.is_empty());

        StubIdPair {
            session_id: parsed.session_id,
            request_id: parsed.request_id,
        }
    });
}

// Measured production receipts and strict floor: with a 30-byte call id and
// 36-byte IDs the stub is 286 bytes, `agent new` is 268 bytes (verbatim, below
// the no-expansion floor), and `agent message` is 287 bytes (+1, stubbed). A
// wording change that moves either receipt across the floor fails here.
#[test]
fn measured_receipts_strict_floor_and_provider_view_stability() {
    let new_receipt = agent_new_receipt(CALL_NEW, SID, RID);
    assert_eq!(new_receipt.len(), 268);
    assert_eq!(
        tool_result_stub_sizes(&one_call(CALL_NEW, "agent", &new_receipt)),
        vec![StubSizes {
            original_bytes: 268,
            stub_bytes: 286,
            stub_shaped: false
        }]
    );
    let history = one_call(CALL_NEW, "agent", &new_receipt);
    let (once, _, first_receipts) = strip_tool_results(history.clone());
    let (twice, _, second_receipts) = strip_tool_results(once.clone());
    assert_eq!(texts(&once)[0], new_receipt);
    assert_eq!(texts(&once), texts(&twice));
    assert!(first_receipts.is_empty());
    assert!(second_receipts.is_empty());

    let message_receipt = agent_message_receipt(CALL_MESSAGE, SID, RID);
    assert_eq!(message_receipt.len(), 287);
    assert_eq!(
        tool_result_stub_sizes(&one_call(CALL_MESSAGE, "agent", &message_receipt)),
        vec![StubSizes {
            original_bytes: 287,
            stub_bytes: 286,
            stub_shaped: false
        }]
    );
    let msg_history = one_call(CALL_MESSAGE, "agent", &message_receipt);
    let (once, _, first_receipts) = strip_tool_results(msg_history.clone());
    let (twice, _, second_receipts) = strip_tool_results(once.clone());
    assert_eq!(texts(&once)[0], id_stub(CALL_MESSAGE, SID, RID, 287));
    assert_eq!(texts(&once)[0].len(), 286);
    assert_eq!(texts(&once), texts(&twice));
    assert_eq!(first_receipts.len(), 1);
    assert!(second_receipts.is_empty());

    use crate::loop_stream::{provider_view_tagged, TaggedMessage};
    let rows = msg_history
        .into_iter()
        .map(TaggedMessage::unassociated)
        .collect();
    let first = provider_view_tagged(rows).unwrap();
    let second = provider_view_tagged(first.clone()).unwrap();
    assert_eq!(first, second);

    let equal = padded_receipt(CALL_NEW, SID, RID, 286);
    assert_eq!(
        stripped_texts(one_call(CALL_NEW, "agent", &equal))[0],
        equal
    );
    let over = padded_receipt(CALL_NEW, SID, RID, 287);
    assert_eq!(
        stripped_texts(one_call(CALL_NEW, "agent", &over))[0],
        id_stub(CALL_NEW, SID, RID, 287)
    );
}

#[test]
fn non_receipts_parallel_calls_unknown_names_and_old_stubs_keep_their_wire_text() {
    // Plain tool result keeps its exact stub text.
    assert_eq!(
        stripped_texts(one_call("call-1", "bash", &"o".repeat(5000)))[0],
        r#"[tool: bash, call_id: call-1, 5000 bytes, pruned for context — full output: sessions {"argv":["output"],"options":{"call_id":"call-1"}}]"#
    );

    // Parallel calls keep their own IDs; unknown tool name still keeps its IDs.
    let parallel = vec![
        assistant(vec![call(CALL_NEW, "agent"), call(CALL_OTHER, "agent")]),
        results(vec![
            tool_result(CALL_NEW, &padded_receipt(CALL_NEW, SID, RID, 900)),
            tool_result(CALL_OTHER, &padded_receipt(CALL_OTHER, SID_B, RID_B, 900)),
        ]),
    ];
    let out = stripped_texts(parallel);
    assert_eq!(out[0], id_stub(CALL_NEW, SID, RID, 900));
    assert_eq!(out[1], id_stub(CALL_OTHER, SID_B, RID_B, 900));

    let cleared = vec![
        assistant(vec![call(CALL_NEW, "agent")]),
        assistant(vec![call(CALL_OTHER, "bash")]),
        results(vec![tool_result(
            CALL_NEW,
            &padded_receipt(CALL_NEW, SID, RID, 900),
        )]),
    ];
    assert_eq!(
        stripped_texts(cleared)[0],
        id_stub(CALL_NEW, SID, RID, 900).replacen("[tool: agent,", "[tool: unknown,", 1)
    );

    // Old-format stub stays byte-identical and unreported next to a new receipt.
    let old = format!(
        r#"[tool: agent, call_id: {CALL_NEW}, 268 bytes — full output: sessions {{"argv":["output"],"options":{{"call_id":"{CALL_NEW}"}}}}]"#
    );
    let mut mixed = one_call(CALL_NEW, "agent", &old);
    mixed.extend(one_call(
        CALL_OTHER,
        "agent",
        &padded_receipt(CALL_OTHER, SID, RID, 900),
    ));
    let (mixed_out, _, receipts) = strip_tool_results(mixed);
    let mixed_out = texts(&mixed_out);
    assert_eq!(mixed_out[0], old);
    assert_eq!(mixed_out[1], id_stub(CALL_OTHER, SID, RID, 900));
    assert_eq!(receipts.len(), 1);
}
