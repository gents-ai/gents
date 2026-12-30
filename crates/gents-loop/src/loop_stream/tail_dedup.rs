//! Forward tail deduplication of read-only tool results
//! (`PromptAssembly.TailDedup`).
//!
//! Only newly appended tail results (`index >= tail_start`) are eligible for
//! replacement; earlier messages in the provider prefix stay byte-identical so
//! prompt/KV caches stay hot.

use gents_protocol::message::{
    AssistantContent, Message, ToolCall, ToolResultContent, UserContent,
};
use rapidhash::{HashMapExt, RapidHashMap};

use crate::tool::{ToolCallEnvelope, ToolDyn, ToolFootprint};

use super::contract::TaggedMessage;
use super::tool_dispatch::value_to_json_string;
use super::turn_threading::tool_result_text;

/// Lean `PromptAssembly.TailDedup.minDedupBytes`.
const MIN_DEDUP_BYTES: usize = 200;

/// Lean `PromptAssembly.TailDedup.Observation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub call_id: String,
    pub tool: String,
    pub args: String,
    pub body: String,
    pub is_read: bool,
    pub is_error: bool,
    pub has_attachments: bool,
    pub is_stubbed: bool,
}

/// Dispatch-time metadata for one newly produced tool result in the current turn.
#[derive(Clone, Debug)]
pub(super) struct TailResultMeta {
    pub is_read: bool,
    pub is_error: bool,
    pub args: String,
}

/// Lean `PromptAssembly.TailDedup.receipt`.
fn receipt(tool: &str, earlier_call_id: &str, original_bytes: usize) -> String {
    format!(
        "[unchanged from earlier {tool} call {earlier_call_id}; original_bytes={original_bytes}; reuse the earlier output in context]"
    )
}

/// Lean `PromptAssembly.TailDedup.eligible`.
fn eligible(obs: &Observation) -> bool {
    obs.is_read
        && !obs.is_error
        && !obs.has_attachments
        && !obs.is_stubbed
        && obs.body.len() >= MIN_DEDUP_BYTES
}

/// Lean `PromptAssembly.TailDedup.dedup`.
pub(super) fn dedup_observations(tail_start: usize, history: &[Observation]) -> Vec<String> {
    let mut epoch: usize = 0;
    let mut seen: RapidHashMap<(usize, &str, &str, &str), &str> = RapidHashMap::new();
    let mut out = Vec::with_capacity(history.len());

    for (idx, obs) in history.iter().enumerate() {
        if !obs.is_read {
            epoch += 1;
            out.push(obs.body.clone());
            continue;
        }
        if !eligible(obs) {
            out.push(obs.body.clone());
            continue;
        }
        let key = (
            epoch,
            obs.tool.as_str(),
            obs.args.as_str(),
            obs.body.as_str(),
        );
        if let Some(&earlier_call_id) = seen.get(&key) {
            if idx >= tail_start {
                let stub = receipt(&obs.tool, earlier_call_id, obs.body.len());
                if stub.len() < obs.body.len() {
                    out.push(stub);
                    continue;
                }
            }
            out.push(obs.body.clone());
        } else {
            seen.insert(key, obs.call_id.as_str());
            out.push(obs.body.clone());
        }
    }
    out
}

fn is_read_footprint(
    tools: &[Box<dyn ToolDyn>],
    name: &str,
    args: &str,
    tool_context: &ToolCallEnvelope,
) -> bool {
    tools
        .iter()
        .find(|tool| tool.name() == name)
        .is_some_and(|tool| tool.footprint(args, tool_context) == ToolFootprint::Read)
}

/// Applies forward tail dedup to `pending_results` against the live prefix in
/// `history` + `new_messages`, leaving the prefix untouched and replacing only
/// eligible duplicate read-only results in `pending_results`.
pub(super) fn dedup_pending_results(
    history: &[TaggedMessage],
    new_messages: &[TaggedMessage],
    tools: &[Box<dyn ToolDyn>],
    tool_context: &ToolCallEnvelope,
    pending_results: &mut [(ToolCall, String, Vec<ToolResultContent>)],
    tail_meta: &[TailResultMeta],
) {
    if pending_results.is_empty() || pending_results.len() != tail_meta.len() {
        return;
    }

    let mut calls: RapidHashMap<String, (String, String)> = RapidHashMap::new();
    let mut observations = Vec::new();

    for row in history.iter().chain(new_messages.iter()) {
        match &row.message {
            Message::Assistant { content, .. } => {
                for part in content {
                    if let AssistantContent::ToolCall(tc) = part {
                        let args = value_to_json_string(&tc.function.arguments);
                        let entry = (tc.function.name.clone(), args);
                        if let Some(call_id) = &tc.call_id {
                            calls.insert(call_id.clone(), entry.clone());
                        }
                        calls.insert(tc.id.clone(), entry);
                    }
                }
            }
            Message::User { content } => {
                let row_stubbed = !row.stub_receipts.is_empty() || row.covered_by_prune_cursor;
                for part in content {
                    if let UserContent::ToolResult(result) = part {
                        let lookup = result
                            .call_id
                            .as_deref()
                            .and_then(|id| calls.get(id))
                            .or_else(|| calls.get(&result.id));
                        let (tool, args, is_read) = match lookup {
                            Some((tool, args)) => (
                                tool.clone(),
                                args.clone(),
                                is_read_footprint(tools, tool, args, tool_context),
                            ),
                            None => (String::new(), String::new(), false),
                        };
                        let has_attachments = result
                            .content
                            .iter()
                            .any(|item| matches!(item, ToolResultContent::Image(_)));
                        let call_id = result
                            .call_id
                            .as_deref()
                            .unwrap_or(result.id.as_str())
                            .to_owned();
                        observations.push(Observation {
                            call_id,
                            tool,
                            args,
                            body: tool_result_text(&result.content),
                            is_read,
                            is_error: false,
                            has_attachments,
                            is_stubbed: row_stubbed,
                        });
                    }
                }
            }
            Message::System { .. } => {}
        }
    }

    let tail_start = observations.len();
    for ((tool_call, _, content), meta) in pending_results.iter().zip(tail_meta.iter()) {
        let has_attachments = content
            .iter()
            .any(|item| matches!(item, ToolResultContent::Image(_)));
        let call_id = tool_call
            .call_id
            .as_deref()
            .unwrap_or(tool_call.id.as_str())
            .to_owned();
        observations.push(Observation {
            call_id,
            tool: tool_call.function.name.clone(),
            args: meta.args.clone(),
            body: tool_result_text(content),
            is_read: meta.is_read,
            is_error: meta.is_error,
            has_attachments,
            is_stubbed: false,
        });
    }

    let rewritten = dedup_observations(tail_start, &observations);
    for (idx, ((tool_call, _, content), original)) in pending_results
        .iter_mut()
        .zip(observations[tail_start..].iter())
        .enumerate()
    {
        let next_body = &rewritten[tail_start + idx];
        if next_body != &original.body {
            tracing::debug!(
                tool = %tool_call.function.name,
                call_id = %original.call_id,
                original_bytes = original.body.len(),
                stub_bytes = next_body.len(),
                "forward tail dedup replaced duplicate read-only tool result"
            );
            *content = vec![ToolResultContent::text(next_body.clone())];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use gents_protocol::message::ToolFunction;

    use crate::test_support::doubles::ReadEchoTool;
    use crate::test_support::fixed_tool::FixedTool;

    #[test]
    fn production_tail_dedup_follows_the_lean_model() {
        use gents_lean_vocab::families::contracts_prompt_assembly_tail_dedup::{
            replay, TailDedupInput,
        };
        replay(|case: &TailDedupInput| {
            let observations: Vec<Observation> = case
                .history
                .iter()
                .map(|obs| Observation {
                    call_id: obs.call_id.clone(),
                    tool: obs.tool.clone(),
                    args: obs.args.clone(),
                    body: obs.body.clone(),
                    is_read: obs.is_read,
                    is_error: obs.is_error,
                    has_attachments: obs.has_attachments,
                    is_stubbed: obs.is_stubbed,
                })
                .collect();
            dedup_observations(case.tail_start as usize, &observations)
        });
    }

    fn assistant_call(id: &str, name: &str, args: serde_json::Value) -> TaggedMessage {
        TaggedMessage::unassociated(Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::ToolCall(ToolCall {
                id: id.to_owned(),
                call_id: Some(id.to_owned()),
                function: ToolFunction {
                    name: name.to_owned(),
                    arguments: args,
                },
                signature: None,
                additional_params: None,
                raw_arguments: None,
            })],
        })
    }

    fn user_result(id: &str, body: &str) -> TaggedMessage {
        TaggedMessage::unassociated(Message::User {
            content: vec![UserContent::tool_result_with_call_id(
                id.to_owned(),
                id.to_owned(),
                vec![ToolResultContent::text(body)],
            )],
        })
    }

    #[test]
    fn dedup_pending_results_stubs_duplicate_read_without_touching_prefix() {
        let tools: Vec<Box<dyn ToolDyn>> = vec![
            Box::new(ReadEchoTool(Arc::new(AtomicUsize::new(0)))),
            Box::new(FixedTool::new("edit", "ok")),
        ];
        let body = "line of source code\n".repeat(20);
        assert!(body.len() >= MIN_DEDUP_BYTES);

        let args = serde_json::json!({"path": "src/lib.rs"});
        let args_str = value_to_json_string(&args);
        let history = vec![
            assistant_call("call_1", "echo", args.clone()),
            user_result("call_1", &body),
        ];
        let history_snapshot = history.clone();

        let mut pending = vec![(
            ToolCall {
                id: "call_2".to_owned(),
                call_id: Some("call_2".to_owned()),
                function: ToolFunction {
                    name: "echo".to_owned(),
                    arguments: args.clone(),
                },
                signature: None,
                additional_params: None,
                raw_arguments: None,
            },
            "internal_2".to_owned(),
            vec![ToolResultContent::text(&body)],
        )];
        let meta = vec![TailResultMeta {
            is_read: true,
            is_error: false,
            args: args_str.clone(),
        }];

        dedup_pending_results(
            &history,
            &[],
            &tools,
            &ToolCallEnvelope::default(),
            &mut pending,
            &meta,
        );

        assert_eq!(history, history_snapshot, "prefix must stay immutable");
        assert_eq!(
            tool_result_text(&pending[0].2),
            receipt("echo", "call_1", body.len())
        );

        let after_write = vec![
            assistant_call("call_1", "echo", args.clone()),
            user_result("call_1", &body),
            assistant_call("call_w", "edit", serde_json::json!({"path": "src/lib.rs"})),
            user_result("call_w", "ok"),
        ];
        let mut pending_after_write = vec![(
            ToolCall {
                id: "call_3".to_owned(),
                call_id: Some("call_3".to_owned()),
                function: ToolFunction {
                    name: "echo".to_owned(),
                    arguments: args,
                },
                signature: None,
                additional_params: None,
                raw_arguments: None,
            },
            "internal_3".to_owned(),
            vec![ToolResultContent::text(&body)],
        )];
        dedup_pending_results(
            &after_write,
            &[],
            &tools,
            &ToolCallEnvelope::default(),
            &mut pending_after_write,
            &meta,
        );
        assert_eq!(
            tool_result_text(&pending_after_write[0].2),
            body,
            "write barrier must bump epoch and prevent dedup"
        );
    }
}
