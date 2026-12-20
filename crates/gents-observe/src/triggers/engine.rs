pub mod durable;

#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct MaterializeBudgetExhausted {
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerDisplay<'a> {
    pub kind: &'a str,
    pub trigger_id: &'a str,
    pub task_id: &'a str,
    pub header: &'a str,
    pub body: &'a str,
}

/// The generated trigger header and the display body it carries. The task id ends at the fixed
/// ` · at:` field, so ids containing `task:` or ` · ` remain whole.
pub fn trigger_display(
    request: &gents_protocol::row::AgentRequestRow,
) -> Option<TriggerDisplay<'_>> {
    let trigger_id = request.caused_by_trigger_id.as_deref()?;
    let kind = match request.caused_by_trigger_kind.as_deref() {
        Some("event") => "event",
        Some("schedule") | None => "scheduled",
        _ => return None,
    };
    let content = request.content.as_deref()?;
    let rest = content.strip_prefix(&format!("[{kind} trigger:{trigger_id} · task:"))?;
    let (task_id, after_at) = rest.split_once(" · at:")?;
    let close = after_at.find("]\n\n")?;
    let body = &after_at[close + 3..];
    let header = &content[..content.len() - body.len() - 2];
    Some(TriggerDisplay {
        kind,
        trigger_id,
        task_id,
        header,
        body,
    })
}

pub fn trigger_display_body(request: &gents_protocol::row::AgentRequestRow) -> Option<&str> {
    let gents_session::request::lifecycle::RequestOrigin::Trigger { .. } =
        gents_session::request::lifecycle::request_origin(request)
    else {
        return None;
    };
    trigger_display(request).map(|display| display.body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_id_runs_to_the_fixed_at_field() {
        let request = gents_protocol::row::AgentRequestRow {
            caused_by_trigger_id: Some("nightly".into()),
            caused_by_trigger_kind: Some("schedule".into()),
            content: Some(
                "[scheduled trigger:nightly · task:task:nightly · sweep · at:2026-12-09T15:19:10Z]\n\nSweep it."
                    .into(),
            ),
            ..Default::default()
        };
        let display = trigger_display(&request).expect("the trigger envelope");
        assert_eq!(display.kind, "scheduled");
        assert_eq!(display.trigger_id, "nightly");
        assert_eq!(display.task_id, "task:nightly · sweep");
        assert_eq!(
            display.header,
            "[scheduled trigger:nightly · task:task:nightly · sweep · at:2026-12-09T15:19:10Z]"
        );
        assert_eq!(display.body, "Sweep it.");
    }
}
