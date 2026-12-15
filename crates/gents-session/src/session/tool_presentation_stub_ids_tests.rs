//! The transcript stub keeps a dispatch receipt's IDs under their own labels
//! and keeps the owning session in its recovery call.

use super::*;

const OWNER: &str = "owner-session";
const CALL: &str = "toolu_01X8pGjKeZYPLjd7fsEK1Hye";
const SID: &str = "86a46b8e-01f1-45da-93a0-ce4ffcbd8f74";
const RID: &str = "24589644-a586-4ce7-9a5e-89a96d0004b1";

fn receipt_body(pad: usize) -> String {
    json!({
        "ok": true,
        "session_id": SID,
        "request_id": RID,
        "tool_call_id": CALL,
        "status": "running",
        "pad": "x".repeat(pad),
    })
    .to_string()
}

// A receipt body gets `result_session_id` and `result_request_id`, and
// the recovery call still names the owning session.
#[test]
fn transcript_stub_keeps_receipt_ids_and_the_owning_session_recovery() {
    let body = receipt_body(600);
    let stub = compact_tool_result_stub("agent", CALL, OWNER, &body);
    let recovery = full_output_recovery_call(OWNER, CALL);
    assert_eq!(
        stub,
        format!(
            "[tool: agent, call_id: {CALL}, result_session_id: {SID}, result_request_id: {RID}, \
             {} bytes, omitted in transcript — full output: sessions {recovery}]",
            body.len()
        )
    );
    let (_, shown) = stub
        .strip_suffix(']')
        .unwrap()
        .rsplit_once(" — full output: sessions ")
        .unwrap();
    let shown: Value = serde_json::from_str(shown).unwrap();
    assert_eq!(shown, recovery);
    assert_eq!(shown["options"]["session_id"], OWNER);
    assert!(!stub.contains(&format!(" session_id: {SID}")));

    let rendered = format_transcript_tool_result("agent", CALL, OWNER, &body, None);
    assert_eq!(rendered, stub);
}

// A result without the receipt shape keeps the stub text it had before.
#[test]
fn transcript_stub_without_receipt_keeps_its_text() {
    let body = "a".repeat(2048);
    assert_eq!(
        compact_tool_result_stub("read", "call-ok", OWNER, &body),
        format!(
            "[tool: read, call_id: call-ok, 2048 bytes, omitted in transcript — full output: sessions {}]",
            full_output_recovery_call(OWNER, "call-ok")
        )
    );
}

// A receipt ID that fails validation is left out of the transcript stub.
#[test]
fn transcript_stub_omits_invalid_receipt_ids() {
    let body = json!({
        "session_id": "bad id, with comma",
        "request_id": RID,
        "tool_call_id": CALL,
        "status": "running",
        "pad": "x".repeat(600),
    })
    .to_string();
    let stub = compact_tool_result_stub("agent", CALL, OWNER, &body);
    assert!(!stub.contains("bad id"), "{stub}");
    assert!(!stub.contains("result_session_id"), "{stub}");
    assert!(
        stub.contains(&format!("result_request_id: {RID}")),
        "{stub}"
    );
}

// The failed-call preview keeps its own text, without IDs.
#[test]
fn failed_call_preview_text_is_unchanged() {
    let failed_row = ToolCallOutcomeRow {
        lifecycle_state: Some(ToolCallState::Failed),
        lifecycle_state_raw: Some("failed".into()),
        status: Some("failed".into()),
        ..Default::default()
    };
    let body = receipt_body(600);
    let rendered = format_transcript_tool_result("agent", CALL, OWNER, &body, Some(&failed_row));
    assert!(rendered.starts_with(&format!("[tool: agent, call_id: {CALL}, status: failed")));
    assert!(!rendered.contains("result_session_id"), "{rendered}");
    assert!(rendered.ends_with(&format!(
        " — full output: sessions {}]",
        full_output_recovery_call(OWNER, CALL)
    )));
}
