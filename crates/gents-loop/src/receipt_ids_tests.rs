use super::*;

const SID: &str = "0b5c2a1e-6f7d-4c3b-9a8e-1d2f3a4b5c6d";
const RID: &str = "7e6d5c4b-3a29-4180-8f7e-6d5c4b3a2918";

fn padded_receipt(session_id: &str, request_id: &str, target_bytes: Option<usize>) -> String {
    let build = |pad: usize| {
        serde_json::json!({
            "ok": true,
            "session_id": session_id,
            "request_id": request_id,
            "tool_call_id": "toolu_01X8pGjKeZYPLjd7fsEK1Hye",
            "status": "running",
            "pad": "x".repeat(pad),
        })
        .to_string()
    };
    match target_bytes {
        Some(target) => {
            let base = build(0).len();
            let body = build(target.saturating_sub(base));
            assert_eq!(body.len(), target);
            body
        }
        None => build(0),
    }
}

#[test]
fn valid_receipt_id_conforms_to_lean() {
    gents_lean_vocab::families::receipt_stub_ids_valid_receipt_id_cases::replay(|value| {
        valid_receipt_id(value)
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum RetainedIds {
    None,
    SessionOnly,
    RequestOnly,
    Both,
}

#[test]
fn select_receipt_ids_conforms_to_lean() {
    gents_lean_vocab::families::shared_receipt_stub_ids_select_receipt_ids::replay::<RetainedIds>(
        |i| {
            let session = if i.session_id_valid {
                SID
            } else {
                "bad id, with comma"
            };
            let request = if i.request_id_valid {
                RID
            } else {
                "bad id, with comma"
            };
            let body = if !i.has_receipt_shape {
                let pad = if i.within_size_cap {
                    0
                } else {
                    MAX_RECEIPT_BYTES + 1
                };
                serde_json::json!({
                    "session_id": session,
                    "request_id": request,
                    "status": "running",
                    "pad": "x".repeat(pad),
                })
                .to_string()
            } else if i.within_size_cap {
                padded_receipt(session, request, Some(MAX_RECEIPT_BYTES))
            } else {
                padded_receipt(session, request, Some(MAX_RECEIPT_BYTES + 1))
            };
            match receipt_ids(&body) {
                (None, None) => RetainedIds::None,
                (Some(s), None) if s == SID => RetainedIds::SessionOnly,
                (None, Some(r)) if r == RID => RetainedIds::RequestOnly,
                (Some(s), Some(r)) if s == SID && r == RID => RetainedIds::Both,
                other => panic!("unexpected receipt_ids outcome for {i:?}: {other:?}"),
            }
        },
    );
}

#[test]
fn receipt_ids_ignores_non_object_non_string_and_nested_bodies() {
    let non_string_session = serde_json::json!({
        "session_id": 7, "request_id": RID, "tool_call_id": "c", "status": "running"
    })
    .to_string();
    let nested_request = serde_json::json!({
        "session_id": SID, "tool_call_id": "c", "status": "ok",
        "request": {"request_id": RID}
    })
    .to_string();
    let array = serde_json::json!([{"session_id": SID, "request_id": RID}]).to_string();
    for body in [
        "not json at all".to_owned(),
        "\"a string\"".to_owned(),
        "42".to_owned(),
        array,
        non_string_session,
        nested_request,
        String::new(),
    ] {
        assert_eq!(receipt_ids(&body), (None, None), "{body}");
    }
}
