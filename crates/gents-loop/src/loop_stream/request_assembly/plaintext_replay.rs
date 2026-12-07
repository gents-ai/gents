use super::filter_assistant_reasoning;
use crate::loop_stream::TaggedMessage;
use gents_protocol::message::{AssistantContent, Message, ReasoningContent, UserContent};
use gents_protocol::output::OutputSource;
use gents_protocol::rendered_request::CaptureScope;

pub(super) fn retain(
    rows: &mut [TaggedMessage],
    request_doc_id: Option<&str>,
    capture_scope: Option<CaptureScope>,
    enabled: bool,
) {
    let mut past_latest_user_input = true;
    for row in rows.iter_mut().rev() {
        if let Message::User { content } = &row.message {
            if content
                .iter()
                .any(|part| !matches!(part, UserContent::ToolResult(_)))
            {
                past_latest_user_input = false;
            }
            continue;
        }
        let Message::Assistant { content, .. } = &row.message else {
            continue;
        };
        let current_provider_turn = row.source.as_ref().is_some_and(|tag| {
            Some(tag.request_doc_id.as_str()) == request_doc_id
                && matches!(tag.source, OutputSource::ProviderTurn { scope, .. }
                    if Some(scope) == capture_scope)
        });
        let announces_tools = content
            .iter()
            .any(|block| matches!(block, AssistantContent::ToolCall(_)));
        filter_assistant_reasoning(row, |reasoning| {
            reasoning.content.retain(|part| {
                enabled
                    && current_provider_turn
                    && past_latest_user_input
                    && announces_tools
                    && matches!(part, ReasoningContent::Text { signature: None, text } if !text.is_empty())
            });
            !reasoning.content.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_messages_body::ReplayTag;
    use gents_protocol::message::{Reasoning, ToolCall, ToolFunction};
    use gents_protocol::rendered_request::CaptureScopeKind;

    #[test]
    fn plaintext_retention_follows_the_lean_model() {
        gents_lean_vocab::families::prompt_assembly_plaintext_replay_retention::replay(|input| {
            let mut content = vec![AssistantContent::Reasoning(Reasoning::new_with_signature(
                "candidate",
                (!input.unsigned_text).then(|| "opaque signature".into()),
            ))];
            if input.announces_tools {
                content.push(AssistantContent::ToolCall(ToolCall::new(
                    "call".into(),
                    ToolFunction::new("test".into(), serde_json::json!({})),
                )));
            }
            let mut assistant = TaggedMessage::unassociated(Message::Assistant {
                id: None,
                request_id: None,
                content,
            });
            let request_doc_id = if input.current_provider_turn {
                "this-request"
            } else {
                "other-request"
            };
            assistant.source = Some(ReplayTag {
                request_doc_id: request_doc_id.into(),
                source: OutputSource::ProviderTurn {
                    scope: CaptureScope {
                        kind: CaptureScopeKind::Inference,
                        seq: if input.current_capture_scope { 1 } else { 2 },
                    },
                    turn_index: 0,
                    attempt: 0,
                },
            });

            let mut rows = vec![
                TaggedMessage::unassociated(Message::user("first input")),
                assistant,
            ];
            if !input.past_latest_user_input {
                rows.push(TaggedMessage::unassociated(Message::user("new input")));
            }
            retain(
                &mut rows,
                Some("this-request"),
                Some(CaptureScope {
                    kind: CaptureScopeKind::Inference,
                    seq: 1,
                }),
                input.enabled,
            );
            let Message::Assistant { content, .. } = &rows[1].message else {
                panic!("fixture must contain an assistant turn");
            };
            content
                .iter()
                .any(|block| matches!(block, AssistantContent::Reasoning(_)))
        });
    }
}
