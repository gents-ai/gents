pub mod durable;

#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct MaterializeBudgetExhausted {
    pub reason: String,
}

pub fn trigger_display_body(request: &gents_protocol::row::AgentRequestRow) -> Option<&str> {
    let gents_session::request::lifecycle::RequestOrigin::Trigger {
        trigger_id,
        trigger_kind,
    } = gents_session::request::lifecycle::request_origin(request)
    else {
        return None;
    };
    let kind = if trigger_kind == Some("event") {
        "event"
    } else {
        "scheduled"
    };
    request
        .content
        .as_deref()?
        .strip_prefix(&format!("[{kind} trigger:{trigger_id} · task:"))?
        .split_once("]\n\n")
        .map(|(_, body)| body)
}
