use super::*;
use crate::claude_messages_body::ReplayCheckpointError;
use crate::provider_input::ProviderInputProfile;

pub fn select_tagged_assistant_blocks(
    source: &TaggedMessage,
    retained_original_indices: &[usize],
) -> Result<TaggedMessage, ReplayCheckpointError> {
    let Message::Assistant {
        id,
        request_id,
        content,
    } = &source.message
    else {
        return Err(ReplayCheckpointError::InvalidAssociation);
    };
    if source.block_indices.len() != content.len()
        || source
            .block_indices
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
    {
        return Err(ReplayCheckpointError::InvalidAssociation);
    }
    let (block_indices, selected): (Vec<_>, Vec<_>) = source
        .block_indices
        .iter()
        .copied()
        .zip(content)
        .filter(|(index, _)| retained_original_indices.contains(index))
        .map(|(index, block)| (index, block.clone()))
        .unzip();
    Ok(TaggedMessage {
        message_time: source.message_time,
        message: Message::Assistant {
            request_id: request_id.clone(),
            id: id.clone(),
            content: selected,
        },
        source: source.source.clone(),
        physical_header: source.physical_header.clone(),
        block_indices,
        stub_receipts: Vec::new(),
        current_request_context: false,
        is_runtime_context: false,
        covered_by_prune_cursor: source.covered_by_prune_cursor,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SourceTagError {
    #[error("canonical provider source was attached to a non-assistant row")]
    NonAssistantSource,
    #[error("provider projection reordered or duplicated a source row")]
    ReorderedOrDuplicatedSourceRow,
    #[error("provider projection emitted an out-of-range source index")]
    OutOfRangeSourceIndex,
    #[error("provider projection changed a source row role")]
    RoleMismatch,
    #[error("provider projection misaligned assistant block indices")]
    MisalignedAssistantBlockIndices,
    #[error("provider projection reordered associated assistant blocks")]
    ReorderedAssistantBlocks,
    #[error("provider projection emitted an out-of-range assistant block index")]
    OutOfRangeAssistantBlockIndex,
    #[error("provider projection: invalidReplayAssociation")]
    InvalidOriginalAssociation,
}

impl SourceTagError {
    #[cfg(test)]
    pub(crate) fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_map_source(error, |cause| cause.downcast_ref::<Self>())
    }
}

fn source_tag_error(error: SourceTagError) -> StreamingError {
    StreamingError::Completion(CompletionError::RequestError(Box::new(error)))
}

fn same_message_role(left: &Message, right: &Message) -> bool {
    matches!(
        (left, right),
        (Message::User { .. }, Message::User { .. })
            | (Message::Assistant { .. }, Message::Assistant { .. })
            | (Message::System { .. }, Message::System { .. })
    )
}

pub(super) fn tagged_from_sourced(
    originals: &[TaggedMessage],
    sourced: Vec<crate::compaction::history::SourcedMessage>,
) -> Result<Vec<TaggedMessage>, StreamingError> {
    if originals
        .iter()
        .any(|row| row.source.is_some() && !matches!(row.message, Message::Assistant { .. }))
    {
        return Err(source_tag_error(SourceTagError::NonAssistantSource));
    }
    let mut previous_source = None;
    sourced
        .into_iter()
        .map(|item| {
            if previous_source.is_some_and(|previous| item.source_index <= previous) {
                return Err(source_tag_error(
                    SourceTagError::ReorderedOrDuplicatedSourceRow,
                ));
            }
            previous_source = Some(item.source_index);
            let original = originals
                .get(item.source_index)
                .ok_or_else(|| source_tag_error(SourceTagError::OutOfRangeSourceIndex))?;
            if original.source.is_some() && !matches!(item.message, Message::Assistant { .. }) {
                return Err(source_tag_error(SourceTagError::NonAssistantSource));
            }
            if !same_message_role(&original.message, &item.message) {
                return Err(source_tag_error(SourceTagError::RoleMismatch));
            }
            if let (
                Message::Assistant {
                    content: original_content,
                    ..
                },
                Message::Assistant { content, .. },
            ) = (&original.message, &item.message)
            {
                if item.block_indices.len() != content.len() {
                    return Err(source_tag_error(
                        SourceTagError::MisalignedAssistantBlockIndices,
                    ));
                }
                if item.block_indices.windows(2).any(|pair| pair[0] >= pair[1]) {
                    return Err(source_tag_error(SourceTagError::ReorderedAssistantBlocks));
                }
                let mut selected = if original.physical_header.is_none()
                    && original.block_indices.is_empty()
                {
                    if item
                        .block_indices
                        .iter()
                        .any(|position| *position >= original_content.len())
                    {
                        return Err(source_tag_error(
                            SourceTagError::OutOfRangeAssistantBlockIndex,
                        ));
                    }
                    TaggedMessage {
                        message_time: original.message_time,
                        message: original.message.clone(),
                        source: original.source.clone(),
                        physical_header: None,
                        block_indices: Vec::new(),
                        stub_receipts: Vec::new(),
                        current_request_context: false,
                        is_runtime_context: false,
                        covered_by_prune_cursor: original.covered_by_prune_cursor,
                    }
                } else {
                    let original_indices = item
                        .block_indices
                        .iter()
                        .map(|position| {
                            original
                                .block_indices
                                .get(*position)
                                .copied()
                                .ok_or_else(|| {
                                    source_tag_error(SourceTagError::OutOfRangeAssistantBlockIndex)
                                })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    select_tagged_assistant_blocks(original, &original_indices)
                        .map_err(|_| source_tag_error(SourceTagError::InvalidOriginalAssociation))?
                };
                selected.message = item.message;
                Ok(selected)
            } else {
                let kept = crate::compaction::history::tool_result_keys(&item.message)
                    .collect::<rapidhash::RapidHashSet<_>>();
                Ok(TaggedMessage {
                    message_time: original.message_time,
                    stub_receipts: original
                        .stub_receipts
                        .iter()
                        .filter(|receipt| kept.contains(&receipt.result_key))
                        .cloned()
                        .collect(),
                    message: item.message,
                    source: original.source.clone(),
                    physical_header: original.physical_header.clone(),
                    block_indices: Vec::new(),
                    current_request_context: original.current_request_context,
                    is_runtime_context: original.is_runtime_context,
                    covered_by_prune_cursor: original.covered_by_prune_cursor,
                })
            }
        })
        .collect()
}

pub fn sanitize_tagged_history(
    rows: Vec<TaggedMessage>,
) -> Result<Vec<TaggedMessage>, StreamingError> {
    let messages = rows.iter().map(|row| row.message.clone()).collect();
    tagged_from_sourced(
        &rows,
        crate::compaction::sanitize_association_with_sources(messages),
    )
}

pub fn provider_view_tagged(
    rows: Vec<TaggedMessage>,
) -> Result<Vec<TaggedMessage>, StreamingError> {
    provider_view_tagged_preserving(rows, |_| false)
}

/// The tagged view a reduction starts from: unread tool results stay
/// verbatim (Lean `Compaction.unreadResults`).
pub fn reduction_view_tagged(
    rows: Vec<TaggedMessage>,
) -> Result<Vec<TaggedMessage>, StreamingError> {
    let unread_from = crate::compaction::history::first_unread_index(
        &rows
            .iter()
            .map(|row| row.message.clone())
            .collect::<Vec<_>>(),
    );
    provider_view_tagged_preserving(rows, |target| target.source_index >= unread_from)
}

pub fn provider_view_tagged_preserving<F>(
    rows: Vec<TaggedMessage>,
    preserve: F,
) -> Result<Vec<TaggedMessage>, StreamingError>
where
    F: Fn(crate::compaction::history::ToolResultPreserveTarget<'_>) -> bool,
{
    let messages = rows.iter().map(|row| row.message.clone()).collect();
    let (sourced, _, receipts) =
        crate::compaction::association_view_with_sources_preserving(messages, preserve);
    let mut rows = rows;
    for receipt in receipts {
        if let Some(row) = rows.get_mut(receipt.source_index) {
            row.stub_receipts.push(receipt);
        }
    }
    tagged_from_sourced(&rows, sourced)
}

/// The stubbing a dispatch reports: the receipts on the rows it sends, the
/// same rows its assembly trace records.
pub(in crate::loop_stream) fn dispatched_stubbing<'a>(
    rows: impl IntoIterator<Item = &'a TaggedMessage>,
) -> gents_protocol::rendered_request::HistoryStubbing {
    crate::compaction::history::stubbing_figures(
        rows.into_iter().flat_map(|row| row.stub_receipts.iter()),
    )
}

pub fn provider_messages(profile: ProviderInputProfile, rows: &[TaggedMessage]) -> Vec<Message> {
    provider_messages_with_time(
        profile,
        gents_protocol::message_time::MessageTimeMode::None,
        rows,
    )
}

pub fn provider_messages_with_time(
    profile: ProviderInputProfile,
    mode: gents_protocol::message_time::MessageTimeMode,
    rows: &[TaggedMessage],
) -> Vec<Message> {
    provider_order(profile, super::project_message_values(mode, rows))
}

pub(in crate::loop_stream) fn provider_order(
    profile: ProviderInputProfile,
    messages: Vec<Message>,
) -> Vec<Message> {
    crate::compaction::history::normalize_assistant_content_order(profile, messages)
}

pub fn association_reduction(
    profile: ProviderInputProfile,
    rows: &[TaggedMessage],
    exact: crate::compaction::ExactReduction<'_>,
) -> Result<crate::compaction::AssociationReduction, crate::compaction::CompactionError> {
    association_reduction_with_time(
        profile,
        gents_protocol::message_time::MessageTimeMode::None,
        rows,
        exact,
    )
}

pub fn association_reduction_with_time(
    profile: ProviderInputProfile,
    mode: gents_protocol::message_time::MessageTimeMode,
    rows: &[TaggedMessage],
    exact: crate::compaction::ExactReduction<'_>,
) -> Result<crate::compaction::AssociationReduction, crate::compaction::CompactionError> {
    let split = exact.compacted_prefix.len();
    if split > rows.len() {
        return Err(crate::compaction::CompactionError::SplitExceedsRows);
    }
    let (prefix, suffix) = rows.split_at(split);
    exact.over_projected_association_view(
        profile,
        super::project_message_values(mode, prefix),
        super::project_message_values(mode, suffix),
        message_values(prefix),
        message_values(suffix),
    )
}
