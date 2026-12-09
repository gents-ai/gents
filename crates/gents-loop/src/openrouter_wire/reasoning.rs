use gents_protocol::message::{Reasoning, ReasoningContent, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider::sse::Items;
use crate::provider::streaming::RawStreamingChoice;
use crate::provider::wire::ToolCallDeltas;

/// One entry of OpenRouter's `reasoning_details`.
#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
#[serde(tag = "type")]
pub(super) enum ReasoningDetail {
    #[serde(rename = "reasoning.summary")]
    Summary {
        id: Option<String>,
        format: Option<String>,
        index: Option<usize>,
        summary: String,
    },
    #[serde(rename = "reasoning.encrypted")]
    Encrypted {
        id: Option<String>,
        format: Option<String>,
        index: Option<usize>,
        data: String,
    },
    #[serde(rename = "reasoning.text")]
    Text {
        id: Option<String>,
        format: Option<String>,
        index: Option<usize>,
        text: Option<String>,
        signature: Option<String>,
    },
}

/// What a tool call's `additional_params` say about its reasoning: the
/// detail itself, or only whose it is.
#[derive(Deserialize)]
#[serde(untagged)]
enum ToolCallReasoning {
    Detail(ReasoningDetail),
    Minimal {
        id: Option<String>,
        format: Option<String>,
    },
}

/// The detail that returns `call`'s signature to the provider that issued it.
pub(super) fn tool_call_detail(call: &ToolCall) -> Option<ReasoningDetail> {
    let encrypted = |id: Option<String>, format| {
        Some(ReasoningDetail::Encrypted {
            id,
            format,
            index: None,
            data: call.signature.clone()?,
        })
    };
    let stated = call
        .additional_params
        .as_ref()
        .and_then(|params| ToolCallReasoning::deserialize(params).ok());
    match stated {
        Some(ToolCallReasoning::Detail(detail)) => Some(detail),
        Some(ToolCallReasoning::Minimal { id, format }) => {
            encrypted(Some(id.or_else(|| call.call_id.clone())?), format)
        }
        None => encrypted(call.call_id.clone(), None),
    }
}

/// `reasoning`'s blocks as details numbered from `first_index`.
pub(super) fn block_details(reasoning: &Reasoning, first_index: usize) -> Vec<ReasoningDetail> {
    reasoning
        .content
        .iter()
        .enumerate()
        .map(|(offset, block)| {
            let id = reasoning.id.clone();
            let index = Some(first_index + offset);
            match block {
                ReasoningContent::Text { text, signature } => ReasoningDetail::Text {
                    id,
                    format: None,
                    index,
                    text: Some(text.clone()),
                    signature: signature.clone(),
                },
                ReasoningContent::Summary(summary) => ReasoningDetail::Summary {
                    id,
                    format: None,
                    index,
                    summary: summary.clone(),
                },
                ReasoningContent::Encrypted(data) | ReasoningContent::Redacted { data } => {
                    ReasoningDetail::Encrypted {
                        id,
                        format: None,
                        index,
                        data: data.clone(),
                    }
                }
            }
        })
        .collect()
}

type IndexedBlocks = Vec<(usize, ReasoningContent)>;

/// An assistant message's details as reasoning, one per detail id in the
/// order the ids first appear, each ordered by the details' own indexes.
pub(super) fn reasoning_blocks(details: &[ReasoningDetail]) -> Vec<Reasoning> {
    let mut groups: Vec<(Option<String>, IndexedBlocks)> = Vec::new();
    for (position, detail) in details.iter().enumerate() {
        let (id, index, content) = match detail {
            ReasoningDetail::Summary {
                id, index, summary, ..
            } => (id, index, ReasoningContent::Summary(summary.clone())),
            ReasoningDetail::Encrypted {
                id, index, data, ..
            } => (id, index, ReasoningContent::Encrypted(data.clone())),
            ReasoningDetail::Text {
                id,
                index,
                text: Some(text),
                signature,
                ..
            } => (
                id,
                index,
                ReasoningContent::Text {
                    text: text.clone(),
                    signature: signature.clone(),
                },
            ),
            ReasoningDetail::Text { text: None, .. } => continue,
        };
        let entry = (index.unwrap_or(position), content);
        match groups.iter_mut().find(|(group, _)| group == id) {
            Some((_, blocks)) => blocks.push(entry),
            None => groups.push((id.clone(), vec![entry])),
        }
    }
    groups
        .into_iter()
        .map(|(id, mut blocks)| {
            blocks.sort_by_key(|(index, _)| *index);
            Reasoning {
                id,
                content: blocks.into_iter().map(|(_, content)| content).collect(),
            }
        })
        .collect()
}

fn details(message: &Value) -> Vec<ReasoningDetail> {
    message
        .get("reasoning_details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|detail| ReasoningDetail::deserialize(detail).ok())
        .collect()
}

impl ReasoningDetail {
    fn key(&self) -> (std::mem::Discriminant<Self>, Option<usize>, Option<&str>) {
        let (Self::Summary { id, index, .. }
        | Self::Encrypted { id, index, .. }
        | Self::Text { id, index, .. }) = self;
        (std::mem::discriminant(self), *index, id.as_deref())
    }

    fn parts_mut(&mut self) -> (&mut Option<String>, &mut Option<String>, &mut Option<usize>) {
        let (Self::Summary {
            id, format, index, ..
        }
        | Self::Encrypted {
            id, format, index, ..
        }
        | Self::Text {
            id, format, index, ..
        }) = self;
        (id, format, index)
    }

    /// Whether `next` is a later fragment of this detail: the same kind,
    /// at the same index and under the same id where both state one.
    fn continues(&self, next: &Self) -> bool {
        let (kind, index, id) = self.key();
        let (next_kind, next_index, next_id) = next.key();
        kind == next_kind
            && (index.is_none() || next_index.is_none() || index == next_index)
            && (id.is_none() || next_id.is_none() || id == next_id)
    }

    /// `next`'s fragments after this detail's own; its id, format and index
    /// are the first any fragment stated.
    fn append(&mut self, mut next: Self) {
        fn push(held: &mut Option<String>, next: Option<String>) {
            if let Some(next) = next {
                held.get_or_insert_with(String::new).push_str(&next);
            }
        }
        let (id, format, index) = self.parts_mut();
        let (next_id, next_format, next_index) = next.parts_mut();
        *id = id.take().or(next_id.take());
        *format = format.take().or(next_format.take());
        *index = index.take().or(next_index.take());
        match (self, next) {
            (Self::Summary { summary, .. }, Self::Summary { summary: next, .. }) => {
                summary.push_str(&next)
            }
            (Self::Encrypted { data, .. }, Self::Encrypted { data: next, .. }) => {
                data.push_str(&next)
            }
            (
                Self::Text {
                    text, signature, ..
                },
                Self::Text {
                    text: next,
                    signature: next_signature,
                    ..
                },
            ) => {
                push(text, next);
                push(signature, next_signature);
            }
            _ => {}
        }
    }
}

/// A stream's reasoning details, each reassembled from the deltas that
/// carry its fragments.
#[derive(Default)]
pub(crate) struct StreamedDetails(Vec<ReasoningDetail>);

impl StreamedDetails {
    /// `delta`'s details, and whether they carry the reasoning its plain
    /// `reasoning` text repeats.
    pub(crate) fn push(&mut self, delta: &Value) -> bool {
        let mut readable = false;
        for detail in details(delta) {
            readable |= !matches!(detail, ReasoningDetail::Encrypted { .. });
            match self.0.iter_mut().find(|held| held.continues(&detail)) {
                Some(held) => held.append(detail),
                None => self.0.push(detail),
            }
        }
        readable
    }

    /// An encrypted detail naming a tool call of the stream signs it, so the call is
    /// replayed with its signature; every other detail is the response's
    /// reasoning.
    pub(crate) fn finish(self, tool_calls: &mut ToolCallDeltas) -> Items {
        let mut reasoning = Vec::new();
        for detail in self.0 {
            let call = match &detail {
                ReasoningDetail::Encrypted {
                    id: Some(id), data, ..
                } => tool_calls.by_id(id).map(|call| (call, data)),
                _ => None,
            };
            match call {
                Some((call, data)) => {
                    call.signature = Some(data.clone());
                    call.additional_params = serde_json::to_value(&detail).ok();
                }
                None => reasoning.push(detail),
            }
        }
        reasoning_blocks(&reasoning)
            .into_iter()
            .flat_map(|block| {
                let id = block.id;
                block
                    .content
                    .into_iter()
                    .map(move |content| RawStreamingChoice::Reasoning {
                        id: id.clone(),
                        content,
                    })
            })
            .collect()
    }
}
