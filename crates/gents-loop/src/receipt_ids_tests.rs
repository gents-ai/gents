use super::*;

const SID: &str = "0b5c2a1e-6f7d-4c3b-9a8e-1d2f3a4b5c6d";
const RID: &str = "7e6d5c4b-3a29-4180-8f7e-6d5c4b3a2918";

fn receipt(session_id: &serde_json::Value, request_id: &serde_json::Value) -> String {
    serde_json::json!({
        "ok": true,
        "session_id": session_id,
        "request_id": request_id,
        "request_doc_id": "bae-00000000-0000-0000-0000-000000000000",
        "tool_call_id": "toolu_01X8pGjKeZYPLjd7fsEK1Hye",
        "await_mode": "background",
        "status": "running",
    })
    .to_string()
}

#[test]
fn receipt_ids_reads_both_ids_of_a_receipt() {
    let body = receipt(&SID.into(), &RID.into());
    assert_eq!(
        receipt_ids(&body),
        (Some(SID.to_owned()), Some(RID.to_owned()))
    );
}

#[test]
fn valid_receipt_id_accepts_the_allowed_alphabet_up_to_the_cap() {
    for id in [
        SID,
        "a",
        "A-z_0.9:x",
        "toolu_01X8pGjKeZYPLjd7fsEK1Hye",
        &"r".repeat(MAX_RECEIPT_ID_BYTES),
    ] {
        assert!(valid_receipt_id(id), "{id:?} should be accepted");
    }
}

#[test]
fn valid_receipt_id_refuses_separators_non_ascii_empty_and_overlong_values() {
    for id in [
        "",
        "has,comma",
        "has space",
        "has]bracket",
        "dash — join",
        "caf\u{e9}",
        "tab\tchar",
        "quote\"d",
        &"r".repeat(MAX_RECEIPT_ID_BYTES + 1),
    ] {
        assert!(!valid_receipt_id(id), "{id:?} should be refused");
    }
}

#[test]
fn receipt_ids_judges_session_and_request_separately() {
    let bad_request = receipt(&SID.into(), &"bad id, with comma".into());
    assert_eq!(receipt_ids(&bad_request), (Some(SID.to_owned()), None));
    let bad_session = receipt(&"x".repeat(129).into(), &RID.into());
    assert_eq!(receipt_ids(&bad_session), (None, Some(RID.to_owned())));
    let both_bad = receipt(&"".into(), &"caf\u{e9}".into());
    assert_eq!(receipt_ids(&both_bad), (None, None));
}

#[test]
fn receipt_ids_reads_nothing_from_a_body_over_the_size_cap() {
    let padded = |pad: usize| {
        serde_json::json!({
            "session_id": SID,
            "request_id": RID,
            "tool_call_id": "c",
            "status": "running",
            "pad": "x".repeat(pad),
        })
        .to_string()
    };
    let frame = padded(0).len();
    let at_cap = padded(MAX_RECEIPT_BYTES - frame);
    assert_eq!(at_cap.len(), MAX_RECEIPT_BYTES);
    assert_eq!(
        receipt_ids(&at_cap),
        (Some(SID.to_owned()), Some(RID.to_owned()))
    );
    let over_cap = padded(MAX_RECEIPT_BYTES - frame + 1);
    assert_eq!(over_cap.len(), MAX_RECEIPT_BYTES + 1);
    assert_eq!(receipt_ids(&over_cap), (None, None));
    let large = padded(1 << 20);
    assert_eq!(receipt_ids(&large), (None, None));
}

#[test]
fn receipt_ids_ignores_bodies_without_the_receipt_shape() {
    let missing_key = serde_json::json!({
        "session_id": SID, "request_id": RID, "status": "running"
    })
    .to_string();
    let non_string_session = serde_json::json!({
        "session_id": 7, "request_id": RID, "tool_call_id": "c", "status": "running"
    })
    .to_string();
    let nested_request = serde_json::json!({
        "session_id": SID, "tool_call_id": "c", "status": "ok",
        "request": {"request_id": RID}
    })
    .to_string();
    let session_only = serde_json::json!({"session_id": SID, "title": "t"}).to_string();
    let array = serde_json::json!([{"session_id": SID, "request_id": RID}]).to_string();
    for body in [
        "not json at all".to_owned(),
        "\"a string\"".to_owned(),
        "42".to_owned(),
        array,
        missing_key,
        non_string_session,
        nested_request,
        session_only,
        String::new(),
    ] {
        assert_eq!(receipt_ids(&body), (None, None), "{body}");
    }
}
