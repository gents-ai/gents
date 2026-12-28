use super::*;
use crate::claude_messages_body::{
    prepare_replay_checkpoint, project_recovered_prefix, replay_stage, select_replay,
    ReplayCheckpointError, ReplayTag, ResolvedReplayEvidence, TaggedAssistantRow,
};
use gents_protocol::error_chain::ErrorChain;

pub(super) mod dispatch;
pub(crate) mod plaintext_replay;
pub(super) mod repair;
pub(super) mod tagged_history;
pub(super) mod turn_budget;

pub(super) fn message_values(rows: &[TaggedMessage]) -> Vec<Message> {
    rows.iter().map(|row| row.message.clone()).collect()
}

pub(super) fn project_message_values(
    mode: gents_protocol::message_time::MessageTimeMode,
    rows: &[TaggedMessage],
) -> Vec<Message> {
    rows.iter()
        .map(|row| {
            crate::provider_input::message_time::project_message(
                &row.message,
                mode,
                row.message_time,
            )
        })
        .collect()
}

pub(super) fn provider_rows(config: &LoopConfig, rows: &[TaggedMessage]) -> Vec<Message> {
    project_message_values(config.provider_input_counter.message_time_mode(), rows)
}

pub fn replay_compaction_prefix_bound(
    rows: &[TaggedMessage],
    required: &[ReplayTag],
) -> Result<Option<usize>, ReplayCheckpointError> {
    let mut assistants = Vec::new();
    for row in rows {
        match &row.message {
            Message::Assistant { id, content, .. } => assistants.push(TaggedAssistantRow {
                source: row.source.clone(),
                physical_header: row.physical_header.clone(),
                block_indices: row.block_indices.clone(),
                id: id.clone(),
                content: content.clone(),
            }),
            _ if row.source.is_some() => return Err(ReplayCheckpointError::InvalidAssociation),
            _ => {}
        }
    }
    prepare_replay_checkpoint(required.to_vec(), assistants, 0)?;
    Ok((!required.is_empty()).then_some(0))
}

fn replay_input_error(message: impl Into<String>) -> StreamingError {
    StreamingError::Completion(CompletionError::RequestError(Box::new(
        std::io::Error::new(std::io::ErrorKind::InvalidInput, message.into()),
    )))
}

pub(super) fn replay_resolution_error(error: ReplayEvidenceResolveError) -> StreamingError {
    match error {
        ReplayEvidenceResolveError::Violation(violation) => {
            StreamingError::Completion(CompletionError::RequestError(Box::new(violation)))
        }
        ReplayEvidenceResolveError::Storage { source } => {
            StreamingError::Completion(CompletionError::ProviderError(format!(
                "loading canonical provider replay evidence failed: {}",
                ErrorChain(source.as_ref()),
            )))
        }
    }
}

pub async fn resolve_replay_evidence(
    replay: &LoopReplayInput,
    requested: &[ReplayTag],
) -> Result<Vec<ReplayEvidenceRow>, StreamingError> {
    let mut distinct = Vec::new();
    for tag in requested {
        if !distinct.contains(tag) {
            distinct.push(tag.clone());
        }
    }
    if distinct.is_empty() {
        return Ok(Vec::new());
    }
    let mut evidence = replay
        .estimate_seed
        .as_ref()
        .and_then(|seed| seed.take())
        .unwrap_or_default()
        .into_iter()
        .filter(|row| distinct.contains(&row.tag))
        .collect::<Vec<_>>();
    let missing = distinct
        .iter()
        .filter(|tag| !evidence.iter().any(|row| &row.tag == *tag))
        .cloned()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let resolve = replay.resolve.as_ref().ok_or_else(|| {
            replay_input_error("reasoning replay has no canonical evidence resolver")
        })?;
        evidence.extend(resolve(missing).await.map_err(replay_resolution_error)?);
    }
    if evidence.iter().any(|row| !distinct.contains(&row.tag)) {
        return Err(replay_input_error(
            "canonical resolver returned an unrequested replay source",
        ));
    }
    Ok(evidence)
}

#[cfg(test)]
#[path = "request_assembly_replay_error_tests.rs"]
mod replay_error_tests;
fn assistant_rows(rows: &[TaggedMessage]) -> (Vec<usize>, Vec<TaggedAssistantRow>) {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| match &row.message {
            Message::Assistant { id, content, .. } => Some((
                index,
                TaggedAssistantRow {
                    source: row.source.clone(),
                    physical_header: row.physical_header.clone(),
                    block_indices: row.block_indices.clone(),
                    id: id.clone(),
                    content: content.clone(),
                },
            )),
            _ => None,
        })
        .unzip()
}

fn apply_assistant_rows(
    rows: &mut [TaggedMessage],
    indices: &[usize],
    selected: Vec<TaggedAssistantRow>,
) -> Result<(), StreamingError> {
    if selected.len() != indices.len() {
        return Err(replay_input_error(
            "reasoning replay changed assistant row cardinality",
        ));
    }
    for (index, selected) in indices.iter().zip(selected) {
        let row = &mut rows[*index];
        if row.source != selected.source {
            return Err(replay_input_error(
                "reasoning replay changed assistant source association",
            ));
        }
        let Message::Assistant { content, .. } = &mut row.message else {
            unreachable!("indices name assistant rows")
        };
        *content = selected.content;
        row.block_indices = selected.block_indices;
        row.physical_header = selected.physical_header;
    }
    Ok(())
}

fn is_empty_assistant(row: &TaggedMessage) -> bool {
    matches!(&row.message, Message::Assistant { content, .. } if content.is_empty())
}

pub(super) fn strip_all_reasoning(rows: &mut Vec<TaggedMessage>) {
    rows.retain_mut(|row| {
        filter_assistant_reasoning(row, |_| false);
        !is_empty_assistant(row)
    });
}

fn filter_assistant_reasoning<F>(row: &mut TaggedMessage, mut retain: F)
where
    F: FnMut(&mut gents_protocol::message::Reasoning) -> bool,
{
    let Message::Assistant { content, .. } = &mut row.message else {
        return;
    };
    let mut indices = row.block_indices.iter();
    let mut kept_indices = Vec::new();
    content.retain_mut(|block| {
        let index = indices.next();
        let keep = match block {
            AssistantContent::Reasoning(reasoning) => retain(reasoning),
            _ => true,
        };
        if keep {
            kept_indices.extend(index.copied());
        }
        keep
    });
    if !row.block_indices.is_empty() {
        row.block_indices = kept_indices;
    }
}

fn drop_empty_assistants_preserving_prompt(
    history: &mut Vec<TaggedMessage>,
    new_messages: &mut Vec<TaggedMessage>,
) -> Result<(), StreamingError> {
    history.retain(|row| !is_empty_assistant(row));
    new_messages.retain(|row| !is_empty_assistant(row));
    if new_messages.is_empty() {
        let prompt = history.pop().ok_or_else(|| {
            replay_input_error(
                "provider request has no non-empty messages after stripping reasoning",
            )
        })?;
        new_messages.push(prompt);
    }
    Ok(())
}

fn split_joined(
    mut joined: Vec<TaggedMessage>,
    history_len: usize,
) -> (Vec<TaggedMessage>, Vec<TaggedMessage>) {
    let new_messages = joined.split_off(history_len);
    (joined, new_messages)
}

async fn build_core(
    history: &[TaggedMessage],
    new_messages: &[TaggedMessage],
    tools: &[Box<dyn ToolDyn>],
    config: &LoopConfig,
) -> Result<CompletionRequest, StreamingError> {
    let mut projected = provider_rows(config, new_messages);
    let prompt = projected.pop().expect("new messages retain a prompt");
    build_request(
        prompt,
        &provider_rows(config, history),
        &projected,
        tools,
        config,
    )
    .await
}

pub fn assemble_new_messages(
    context_message: Option<Message>,
    prompt: TaggedMessage,
) -> Vec<TaggedMessage> {
    let mut new_messages: Vec<TaggedMessage> = Vec::with_capacity(2);
    if let Some(context_message) = context_message {
        new_messages.push(TaggedMessage::unassociated(context_message));
    }
    new_messages.push(prompt);
    new_messages
}

/// What reads a request's stored history (Lean
/// `PromptAssembly.RequestContext.HistoryReader`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryReader {
    Dispatch,
    AdmissionEstimate,
    Summarizer,
}

/// Lean `PromptAssembly.RequestContext.keepsStoredContext`.
pub fn keeps_stored_context(
    reader: HistoryReader,
    current_request: bool,
    covered_by_prune_cursor: bool,
) -> bool {
    match reader {
        HistoryReader::Dispatch | HistoryReader::AdmissionEstimate => {
            current_request || !covered_by_prune_cursor
        }
        HistoryReader::Summarizer => false,
    }
}

/// `rows` as `reader` reads them: keeping runtime `<context>` rows according to
/// `keeps_stored_context(reader, current_request, covered_by_prune_cursor)`.
pub fn stored_history<T, R, C, P>(
    reader: HistoryReader,
    rows: Vec<T>,
    is_runtime_context: R,
    is_current_request: C,
    is_covered_by_prune_cursor: P,
) -> Vec<T>
where
    R: Fn(&T) -> bool,
    C: Fn(&T) -> bool,
    P: Fn(&T) -> bool,
{
    rows.into_iter()
        .filter(|row| {
            !is_runtime_context(row)
                || keeps_stored_context(
                    reader,
                    is_current_request(row),
                    is_covered_by_prune_cursor(row),
                )
        })
        .collect()
}

pub fn is_request_context_message(message: &Message) -> bool {
    let Message::User { content } = message else {
        return false;
    };
    let [UserContent::Text(text)] = content.as_slice() else {
        return false;
    };
    let trimmed = text.text.trim();
    trimmed.starts_with("<context>") && trimmed.ends_with("</context>")
}

pub async fn assemble_provider_request(
    history: &mut Vec<TaggedMessage>,
    new_messages: &mut Vec<TaggedMessage>,
    tools: &[Box<dyn ToolDyn>],
    config: &LoopConfig,
    replay: &LoopReplayInput,
) -> Result<CompletionRequest, StreamingError> {
    if let Some(guard) = &config.configuration_guard {
        guard().await.map_err(|error| {
            StreamingError::Completion(CompletionError::RequestError(Box::new(error)))
        })?;
    }
    let profile_wire = config.provider_input_counter.profile().replay_wire();
    if replay.wire.is_some() && replay.wire != profile_wire {
        return Err(replay_input_error(
            "replay wire differs from built provider profile",
        ));
    }
    let history_len = history.len();
    let mut joined = std::mem::take(history);
    joined.append(new_messages);
    let input_counter = &config.provider_input_counter;
    if input_counter.profile() == crate::provider_input::ProviderInputProfile::OpenAiChatCompletions
    {
        plaintext_replay::retain(
            &mut joined,
            replay.request_doc_id.as_deref(),
            replay.plaintext_capture_scope,
            input_counter.replays_plaintext_reasoning(),
        );
        (*history, *new_messages) = split_joined(joined, history_len);
        drop_empty_assistants_preserving_prompt(history, new_messages)?;
        return build_core(history, new_messages, tools, config).await;
    }
    let (indices, mut rows) = assistant_rows(&joined);
    let has_reasoning = rows.iter().any(|row| {
        row.content
            .iter()
            .any(|block| matches!(block, AssistantContent::Reasoning(_)))
    });
    let row_has_replayable =
        |row: &TaggedAssistantRow, wire: crate::claude_messages_body::ReplayWire| {
            row.content.iter().any(|block| match block {
                AssistantContent::Reasoning(reasoning) => {
                    crate::claude_messages_body::replayable_reasoning(wire, &reasoning.content)
                }
                _ => false,
            })
        };
    let selection = match (has_reasoning, profile_wire, replay.issuer.as_ref()) {
        (true, Some(wire), Some(issuer))
            if replay.wire == Some(wire)
                && rows.iter().any(|row| row_has_replayable(row, wire)) =>
        {
            Some((wire, issuer))
        }
        _ => None,
    };
    let Some((wire, issuer)) = selection else {
        (*history, *new_messages) = split_joined(joined, history_len);
        if has_reasoning {
            strip_all_reasoning(history);
            strip_all_reasoning(new_messages);
        }
        drop_empty_assistants_preserving_prompt(history, new_messages)?;
        return build_core(history, new_messages, tools, config).await;
    };
    // Lean `PromptAssembly.ClaudeMap.rowNeedsReplayEvidence`: only request
    // canonical evidence for rows carrying reasoning replayable on `wire`.
    let tags = rows
        .iter()
        .filter(|row| row_has_replayable(row, wire))
        .filter_map(|row| row.source.clone())
        .collect::<Vec<_>>();
    let evidence = resolve_replay_evidence(replay, &tags).await?;
    let resolve = |tag: &ReplayTag| -> Vec<ResolvedReplayEvidence> {
        evidence
            .iter()
            .filter(|row| row.tag == *tag)
            .map(|row| row.evidence.clone())
            .collect()
    };
    for row in rows
        .iter_mut()
        .filter(|row| row.physical_header.is_none() && row.block_indices.is_empty())
    {
        if let Some(tag) = &row.source {
            if let [evidence] = resolve(tag).as_slice() {
                if evidence.origin == crate::claude_messages_body::ReplayOrigin::AcceptedProvider
                    && evidence.complete
                {
                    row.physical_header = Some(evidence.physical_header.clone());
                    row.block_indices = (0..row.content.len()).collect();
                }
            }
        }
    }
    rows = project_recovered_prefix(&rows, resolve);
    apply_assistant_rows(
        &mut joined,
        &indices,
        replay_stage(&rows, issuer, wire, resolve),
    )?;
    let (mut stage_history, mut stage_new) = split_joined(joined.clone(), history_len);
    drop_empty_assistants_preserving_prompt(&mut stage_history, &mut stage_new)?;
    let mut core = build_core(&stage_history, &stage_new, tools, config).await?;
    let mut body = config
        .provider_input_counter
        .project_body(&core)
        .map_err(|error| {
            replay_input_error(format!(
                "provider replay projection: {}",
                ErrorChain(&error)
            ))
        })?;
    if let Some(files) = &config.provider_call.files {
        files.name_known(&mut body);
    }
    let stage_body =
        crate::provider_input::replay_frontier::flatten(&body, wire).map_err(|error| {
            replay_input_error(format!(
                "provider replay projection: {}",
                ErrorChain(&error)
            ))
        })?;
    apply_assistant_rows(
        &mut joined,
        &indices,
        select_replay(&rows, issuer, wire, resolve, &stage_body),
    )?;
    (*history, *new_messages) = split_joined(joined, history_len);
    drop_empty_assistants_preserving_prompt(history, new_messages)?;
    super::replace_core_chat_history(&mut core, config, history, new_messages).await?;
    Ok(core)
}

#[cfg(test)]
#[path = "request_assembly_dispatch_tests.rs"]
mod dispatch_tests;

#[cfg(test)]
mod pushdown_tests;
