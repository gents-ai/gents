use super::filter_assistant_reasoning;
use crate::loop_stream::TaggedMessage;
use gents_protocol::message::{AssistantContent, Message, ReasoningContent};
use gents_protocol::output::OutputSource;
use gents_protocol::rendered_request::CaptureScope;

/// Lean `PromptAssembly.PlaintextReplay.keep`: preserve unsigned plaintext
/// reasoning across both intra-request tool continuations and warm
/// cross-request follow-ups, clearing it once `covered_by_prune_cursor` marks
/// the row behind a committed sticky `PruneEntry` cursor.
pub fn retain(
    rows: &mut [TaggedMessage],
    request_doc_id: Option<&str>,
    capture_scope: Option<CaptureScope>,
    enabled: bool,
) {
    for row in rows.iter_mut() {
        let Message::Assistant { content, .. } = &row.message else {
            continue;
        };
        let (provider_turn, current_request, current_capture_scope) = match row.source.as_ref() {
            Some(tag) => match tag.source {
                OutputSource::ProviderTurn { scope, .. } => (
                    true,
                    Some(tag.request_doc_id.as_str()) == request_doc_id,
                    Some(scope) == capture_scope,
                ),
                _ => (false, false, false),
            },
            None => (false, false, false),
        };
        let covered_by_prune_cursor = row.covered_by_prune_cursor;
        let has_visible_content = content.iter().any(|block| {
            matches!(
                block,
                AssistantContent::Text(_) | AssistantContent::ToolCall(_)
            )
        });
        let keep_row = enabled
            && provider_turn
            && (!current_request || current_capture_scope)
            && !covered_by_prune_cursor
            && has_visible_content;
        filter_assistant_reasoning(row, |reasoning| {
            reasoning.content.retain(|part| {
                keep_row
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
            if input.has_visible_content {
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
            assistant.covered_by_prune_cursor = input.covered_by_prune_cursor;
            if input.provider_turn {
                let request_doc_id = if input.current_request {
                    "this-request"
                } else {
                    "prior-request"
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
            }

            let mut rows = vec![
                TaggedMessage::unassociated(Message::user("first input")),
                assistant,
            ];
            if !input.current_request {
                rows.push(TaggedMessage::unassociated(Message::user(
                    "follow-up input",
                )));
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
