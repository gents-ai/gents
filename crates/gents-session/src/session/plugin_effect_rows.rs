use anyhow::{Context, Result};
use gents_protocol::output::rows::decode_scoped_request_output_segments;
use gents_protocol::output::{
    reconstruction::{reconstruct_stream, ObservedSegment},
    OutputOutcome, OutputSource, OutputWriter, PayloadRef, SourceClose, StreamDeclaration,
    StreamPayload,
};
use gents_protocol::plugin_tool_call_limits::{
    MAX_COMPOSITION_DEPTH, MAX_EFFECTS, MAX_PAYLOAD_BYTES,
};
use gents_protocol::tool_call::ToolCallState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginCompositionAncestry {
    plugin_effect_depth: u32,
    spawned_by_plugin_child: bool,
}

impl PluginCompositionAncestry {
    pub const fn root() -> Self {
        Self {
            plugin_effect_depth: 0,
            spawned_by_plugin_child: false,
        }
    }

    pub const fn plugin_effect_depth(self) -> u32 {
        self.plugin_effect_depth
    }

    pub const fn spawned_by_plugin_child(self) -> bool {
        self.spawned_by_plugin_child
    }

    pub const fn can_admit_plugin_effect(self) -> bool {
        !self.spawned_by_plugin_child && self.plugin_effect_depth < MAX_COMPOSITION_DEPTH
    }

    pub const fn into_spawned_background(self) -> Self {
        Self {
            plugin_effect_depth: 0,
            spawned_by_plugin_child: self.spawned_by_plugin_child || self.plugin_effect_depth > 0,
        }
    }

    pub const fn into_plugin_effect(self) -> Option<Self> {
        if self.can_admit_plugin_effect() {
            Some(Self {
                plugin_effect_depth: self.plugin_effect_depth + 1,
                spawned_by_plugin_child: false,
            })
        } else {
            None
        }
    }

    pub fn into_read_plugin_effect(
        self,
        parent_lifecycle_state: &str,
        parent_started_at: Option<&str>,
    ) -> Option<Self> {
        let state = ToolCallState::from_persisted(parent_lifecycle_state)?;
        let dispatched = !matches!(state, ToolCallState::Pending)
            && parent_started_at.is_some_and(|value| !value.trim().is_empty());
        if dispatched {
            self.into_plugin_effect()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginEffectBinding {
    pub parent_tool_call_doc_id: String,
    pub ordinal: u32,
}

impl PluginEffectBinding {
    pub fn internal_id(parent_tool_call_doc_id: &str, ordinal: u32) -> String {
        format!("plugin-effect:{parent_tool_call_doc_id}:{ordinal}")
    }

    pub fn decode(
        parent_tool_call_doc_id: Option<&str>,
        ordinal: Option<u32>,
        spawned: bool,
        tool_call_id: &str,
    ) -> anyhow::Result<Option<Self>> {
        match (parent_tool_call_doc_id, ordinal) {
            (None, None) => Ok(None),
            (Some(parent), Some(ordinal))
                if !parent.is_empty()
                    && (1..=MAX_EFFECTS).contains(&ordinal)
                    && !spawned
                    && tool_call_id == Self::internal_id(parent, ordinal) =>
            {
                Ok(Some(Self {
                    parent_tool_call_doc_id: parent.to_owned(),
                    ordinal,
                }))
            }
            _ => anyhow::bail!("invalid plugin effect provenance"),
        }
    }
}

/// The tool call a plugin effect derived, and the execution generation of
/// the request that wrote its arguments.
pub struct PluginEffectCall<'a> {
    pub tool_call_doc_id: &'a str,
    pub tool_call_id: &'a str,
    pub tool_name: &'a str,
    pub execution_generation: &'a str,
}

pub fn arguments_from_rows(
    rows: &[serde_json::Value],
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_id: &str,
    call: PluginEffectCall<'_>,
) -> Result<(PayloadRef, String)> {
    let records =
        decode_scoped_request_output_segments(rows, node_did, Some(session_id), requester_did)?;
    arguments_from_decoded_rows(&records, request_doc_id, call)
}

pub fn arguments_from_decoded_rows(
    records: &[gents_protocol::output::rows::OutputSegmentRow],
    request_doc_id: &str,
    call: PluginEffectCall<'_>,
) -> Result<(PayloadRef, String)> {
    let PluginEffectCall {
        tool_call_doc_id: child,
        tool_call_id: internal_id,
        tool_name: name,
        execution_generation: generation,
    } = call;
    let source = OutputSource::ToolEffectArguments {
        tool_call_doc_id: child.to_owned(),
    };
    let records = records
        .iter()
        .filter(|row| row.segment.source == source)
        .collect::<Vec<_>>();
    anyhow::ensure!(
        records.len() == 1,
        "plugin effect requires one immutable arguments source"
    );
    let record = records[0];
    anyhow::ensure!(
        record.segment.request_doc_id == request_doc_id
            && matches!(&record.segment.writer, OutputWriter::RequestExecution { execution_generation }
            if execution_generation == generation)
            && matches!(&record.segment.close, Some(SourceClose::Closed { outcome: OutputOutcome::Complete,
            segments: 1, stream_bytes }) if stream_bytes.len() == 1),
        "invalid plugin arguments closure"
    );
    let reference = PayloadRef {
        close_doc_id: record.doc_id.clone(),
        stream: 0,
    };
    let reconstructed = reconstruct_stream(
        &[ObservedSegment {
            doc_id: &record.doc_id,
            segment: &record.segment,
        }],
        &[],
        &[],
        &reference,
    )?;
    anyhow::ensure!(
        reconstructed.declaration
            == StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::ToolArguments {
                    id: internal_id.to_owned(),
                    call_id: None,
                    name: name.to_owned()
                }
            },
        "plugin argument declaration changed tool identity"
    );
    anyhow::ensure!(
        reconstructed.text.len() <= MAX_PAYLOAD_BYTES,
        "plugin arguments exceed their payload bound"
    );
    let _: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&reconstructed.text)
            .context("plugin effect arguments must be a JSON object")?;
    Ok((reference, reconstructed.text))
}

pub fn receipt_source(session: &str, tool: &str) -> OutputSource {
    OutputSource::Authored {
        key: format!("{session}:background-receipt:{tool}"),
    }
}

pub fn receipt_from_rows(
    rows: &[serde_json::Value],
    node: &str,
    session: &str,
    requester: Option<&str>,
    request: &str,
    tool: &str,
) -> Result<Option<String>> {
    let records = decode_scoped_request_output_segments(rows, node, Some(session), requester)?;
    receipt_from_decoded_rows(&records, session, request, tool)
}

pub fn receipt_from_decoded_rows(
    records: &[gents_protocol::output::rows::OutputSegmentRow],
    session: &str,
    request: &str,
    tool: &str,
) -> Result<Option<String>> {
    let source = receipt_source(session, tool);
    let matching = records
        .iter()
        .filter(|row| row.segment.source == source)
        .collect::<Vec<_>>();
    anyhow::ensure!(matching.len() <= 1, "ambiguous plugin receipt");
    let Some(row) = matching.first() else {
        return Ok(None);
    };
    anyhow::ensure!(
        row.segment.request_doc_id == request
            && row.segment.writer
                == OutputWriter::ToolExecution {
                    tool_call_doc_id: tool.to_owned()
                }
            && matches!(
                row.segment.close,
                Some(SourceClose::Closed {
                    outcome: OutputOutcome::Complete,
                    ..
                })
            ),
        "plugin receipt has invalid ownership or closure"
    );
    let observed = [ObservedSegment {
        doc_id: &row.doc_id,
        segment: &row.segment,
    }];
    let reconstructed = reconstruct_stream(
        &observed,
        &[],
        &[],
        &PayloadRef {
            close_doc_id: row.doc_id.clone(),
            stream: 0,
        },
    )?;
    anyhow::ensure!(
        matches!(reconstructed.declaration.payload, StreamPayload::ToolOutput),
        "plugin receipt is not tool output"
    );
    Ok(Some(reconstructed.text))
}

#[cfg(test)]
mod tests {
    use super::PluginCompositionAncestry;

    #[test]
    fn read_parent_eligibility_conforms_to_lean() {
        gents_lean_vocab::families::plugin_effects_read_parent_eligibility::replay(|input| {
            let ancestry = if input.spawned_by_plugin_child {
                let mut current = PluginCompositionAncestry::root()
                    .into_plugin_effect()
                    .map(PluginCompositionAncestry::into_spawned_background);
                for _ in 0..input.parent_depth {
                    current = current.and_then(PluginCompositionAncestry::into_plugin_effect);
                }
                current
            } else {
                let mut current = Some(PluginCompositionAncestry::root());
                for _ in 0..input.parent_depth {
                    current = current.and_then(PluginCompositionAncestry::into_plugin_effect);
                }
                current
            };
            let started_at = input.has_started_at.then_some("2026-01-01T00:00:00Z");
            ancestry
                .and_then(|parent| parent.into_read_plugin_effect(&input.parent_state, started_at))
                .is_some()
        });
    }
}
