use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use gents_protocol::graphql::graphql_string_list_literal;
use gents_protocol::message::{
    AssistantContent, Message, ReasoningContent, ToolResultContent, UserContent,
};
use gents_protocol::output::rows::{
    decode_transcript_message_row, TranscriptMessageRow, AGENT_MESSAGE_FIELDS,
};
use gents_protocol::session::{decode_session_row, AgentSession, AGENT_SESSION_FIELDS};
use gents_session::session::TxnCanonicalReader;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde_json::Value;

use super::types::{
    DatasetExportError, DatasetExportOptions, DatasetMessage, DatasetRow, DatasetRowMetadata,
    DatasetToolCall, DatasetToolFunction, ExportSource, SessionEligibility, SkipBreakdown,
};

const SESSION_BATCH_SIZE: usize = 64;

/// Lean `Observe.DatasetExport.decideSessionEligibility`.
pub fn decide_session_eligibility(
    source_matches: bool,
    is_archived: bool,
    include_archived: bool,
    meets_min_turns: bool,
    only_verified: bool,
    is_verified: bool,
) -> SessionEligibility {
    if !source_matches {
        SessionEligibility::SkipSourceMismatch
    } else if is_archived && !include_archived {
        SessionEligibility::SkipArchived
    } else if !meets_min_turns {
        SessionEligibility::SkipTooFewTurns
    } else if only_verified && !is_verified {
        SessionEligibility::SkipUnverified
    } else {
        SessionEligibility::Eligible
    }
}

pub struct LoadedCandidates {
    pub sessions_scanned: usize,
    pub rows: Vec<DatasetRow>,
    pub skipped: SkipBreakdown,
}

#[derive(Default)]
struct NativeRequestMeta {
    models: BTreeSet<String>,
    reasoning_effort: Option<String>,
    request_ids: Vec<String>,
}

pub async fn load_candidate_rows(
    access: &ConfigAccess,
    node_did: &str,
    options: &DatasetExportOptions,
) -> Result<LoadedCandidates, DatasetExportError> {
    let node_did_owned = node_did.to_owned();
    let options_owned = options.clone();
    access
        .transact_readonly("dataset_export.load_candidates", move |txn| {
            let node_did = node_did_owned.clone();
            let options = options_owned.clone();
            Box::pin(async move { load_candidates_in_txn(txn, &node_did, &options).await })
        })
        .await
        .map_err(DatasetExportError::Store)
}

async fn load_candidates_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    options: &DatasetExportOptions,
) -> Result<LoadedCandidates> {
    let mut sessions =
        list_authorized_sessions(txn, node_did, options.agent_did.as_deref()).await?;
    sessions.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.session_id.cmp(&right.session_id))
    });

    let sessions_scanned = sessions.len();
    let mut skipped = SkipBreakdown::default();

    let native_session_ids: Vec<String> = sessions
        .iter()
        .filter(|s| session_external_import(s).is_none())
        .map(|s| s.session_id.clone())
        .collect();
    let native_meta = load_native_request_meta(txn, node_did, &native_session_ids).await?;

    let verified_sessions = load_verified_sessions(txn, node_did, &sessions, &native_meta).await?;

    let mut rows = Vec::new();
    for session in sessions {
        let Some(source) = classify_session_source(&session) else {
            skipped.source_mismatch += 1;
            continue;
        };
        let source_matches = options.sources.is_empty() || options.sources.contains(&source);
        let is_archived = session.archived_at.is_some();

        // Check pre-transcript eligibility flags first so we avoid loading messages for filtered sessions.
        let pre_eligibility = decide_session_eligibility(
            source_matches,
            is_archived,
            options.include_archived,
            true,
            false,
            false,
        );
        match pre_eligibility {
            SessionEligibility::SkipSourceMismatch => {
                skipped.source_mismatch += 1;
                continue;
            }
            SessionEligibility::SkipArchived => {
                skipped.archived += 1;
                continue;
            }
            SessionEligibility::Eligible
            | SessionEligibility::SkipTooFewTurns
            | SessionEligibility::SkipUnverified => {}
        }

        if !matches_time_window(
            &session.created_at,
            options.since.as_deref(),
            options.until.as_deref(),
        ) {
            skipped.time_range += 1;
            continue;
        }
        if !matches_tags(&session.tags, &options.tags) {
            skipped.tag_mismatch += 1;
            continue;
        }

        let ext = session_external_import(&session);
        let (models, repo_name, project_path, git_branch, reasoning_effort) = match ext {
            Some(ext) => (
                ext.models.clone(),
                ext.repo_name.clone(),
                ext.project_path.clone(),
                ext.git_branch.clone(),
                ext.reasoning_effort.clone(),
            ),
            None => match native_meta.get(&session.session_id) {
                Some(meta) => (
                    meta.models.iter().cloned().collect(),
                    None,
                    None,
                    None,
                    meta.reasoning_effort.clone(),
                ),
                None => (Vec::new(), None, None, None, None),
            },
        };

        if let Some(model_filter) = options.model.as_deref() {
            let needle = model_filter.trim().to_ascii_lowercase();
            if !needle.is_empty()
                && !models
                    .iter()
                    .any(|m| m.to_ascii_lowercase().contains(&needle))
            {
                skipped.model_mismatch += 1;
                continue;
            }
        }
        if let Some(project_filter) = options.project.as_deref() {
            let needle = project_filter.trim().to_ascii_lowercase();
            if !needle.is_empty() {
                let matched = repo_name
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(&needle))
                    || project_path
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(&needle))
                    || session
                        .title
                        .as_ref()
                        .is_some_and(|t| t.text.to_ascii_lowercase().contains(&needle))
                    || session
                        .tags
                        .iter()
                        .any(|tag| tag.to_ascii_lowercase().contains(&needle));
                if !matched {
                    skipped.project_mismatch += 1;
                    continue;
                }
            }
        }

        let is_verified = verified_sessions.contains(&session.session_id);
        let verified_check = decide_session_eligibility(
            true,
            is_archived,
            options.include_archived,
            true,
            options.only_verified,
            is_verified,
        );
        if verified_check == SessionEligibility::SkipUnverified {
            skipped.unverified += 1;
            continue;
        }

        let canonical_messages = load_session_canonical_messages(
            txn,
            node_did,
            &session.session_id,
            session.requester_did.as_deref(),
        )
        .await?;
        let messages = convert_messages(
            &canonical_messages,
            options.include_tool_calls,
            options.include_reasoning,
        );
        let turns = count_completed_turns(&messages);
        let final_eligibility = decide_session_eligibility(
            source_matches,
            is_archived,
            options.include_archived,
            turns >= options.min_turns,
            options.only_verified,
            is_verified,
        );
        if final_eligibility != SessionEligibility::Eligible {
            match final_eligibility {
                SessionEligibility::SkipTooFewTurns => skipped.too_few_turns += 1,
                SessionEligibility::SkipUnverified => skipped.unverified += 1,
                SessionEligibility::SkipArchived => skipped.archived += 1,
                SessionEligibility::SkipSourceMismatch => skipped.source_mismatch += 1,
                SessionEligibility::Eligible => {}
            }
            continue;
        }

        rows.push(DatasetRow {
            messages,
            metadata: DatasetRowMetadata {
                session_id: session.session_id,
                agent_did: session.agent_did,
                source: source.as_str().to_owned(),
                created_at: session.created_at,
                models,
                repo_name,
                git_branch,
                reasoning_effort,
                tags: session.tags,
                turns,
                verified: is_verified,
                redacted: false,
                redaction_counts: BTreeMap::new(),
            },
        });

        if options.limit.is_some_and(|limit| rows.len() >= limit) {
            break;
        }
    }

    Ok(LoadedCandidates {
        sessions_scanned,
        rows,
        skipped,
    })
}

fn session_external_import(
    session: &AgentSession,
) -> Option<&gents_protocol::session::ExternalSessionProvenance> {
    session
        .provenance
        .as_ref()
        .and_then(|prov| prov.external_import.as_ref())
}

fn classify_session_source(session: &AgentSession) -> Option<ExportSource> {
    match session_external_import(session) {
        None => Some(ExportSource::Native),
        Some(ext) => ExportSource::parse(&ext.source).ok(),
    }
}

fn matches_time_window(created_at: &str, since: Option<&str>, until: Option<&str>) -> bool {
    if let Some(since) = since.map(str::trim).filter(|v| !v.is_empty()) {
        if created_at < since {
            return false;
        }
    }
    if let Some(until) = until.map(str::trim).filter(|v| !v.is_empty()) {
        // Prefix-friendly inclusive comparison: `2026-12-04` includes `2026-12-04T23:59:59Z`.
        let cmp_len = created_at.len().min(until.len());
        if &created_at[..cmp_len] > until {
            return false;
        }
    }
    true
}

fn matches_tags(session_tags: &[String], required_tags: &[String]) -> bool {
    if required_tags.is_empty() {
        return true;
    }
    required_tags.iter().all(|req| {
        let needle = req.trim();
        !needle.is_empty()
            && session_tags
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case(needle))
    })
}

async fn list_authorized_sessions(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: Option<&str>,
) -> Result<Vec<AgentSession>> {
    let mut filter_parts = vec![format!(
        r#"node_did: {{ _eq: "{}" }}"#,
        escape_graphql_string(node_did)
    )];
    if let Some(agent) = agent_did.map(str::trim).filter(|v| !v.is_empty()) {
        filter_parts.push(format!(
            r#"agent_did: {{ _eq: "{}" }}"#,
            escape_graphql_string(agent)
        ));
    }
    let query = format!(
        r#"{{ AgentSession(filter: {{ {} }}) {{ {AGENT_SESSION_FIELDS} }} }}"#,
        filter_parts.join(", ")
    );
    let response = txn.execute(&query).await?;
    let rows = extract_rows(&response, "AgentSession")?;
    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        let decoded = decode_session_row(row).context("decoding AgentSession row")?;
        sessions.push(decoded.session);
    }
    Ok(sessions)
}

async fn load_native_request_meta(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_ids: &[String],
) -> Result<RapidHashMap<String, NativeRequestMeta>> {
    let mut result = RapidHashMap::new();
    if session_ids.is_empty() {
        return Ok(result);
    }
    let escaped_node = escape_graphql_string(node_did);
    for chunk in session_ids.chunks(SESSION_BATCH_SIZE) {
        let id_list = graphql_string_list_literal(chunk);
        let query = format!(
            r#"{{ AgentRequest(filter: {{ node_did: {{ _eq: "{escaped_node}" }}, session_id: {{ _in: {id_list} }} }}) {{ request_id session_id executed_model_name executed_reasoning_effort }} }}"#
        );
        let response = txn.execute(&query).await?;
        let Ok(rows) = extract_rows(&response, "AgentRequest") else {
            continue;
        };
        for row in rows {
            let Some(session_id) = row.get("session_id").and_then(Value::as_str) else {
                continue;
            };
            let entry = result
                .entry(session_id.to_owned())
                .or_insert_with(NativeRequestMeta::default);
            if let Some(req_id) = row
                .get("request_id")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                entry.request_ids.push(req_id.to_owned());
            }
            if let Some(model) = row
                .get("executed_model_name")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                entry.models.insert(model.to_owned());
            }
            if entry.reasoning_effort.is_none() {
                if let Some(effort) = row
                    .get("executed_reasoning_effort")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    entry.reasoning_effort = Some(effort.to_owned());
                }
            }
        }
    }
    Ok(result)
}

async fn load_verified_sessions(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    sessions: &[AgentSession],
    native_meta: &RapidHashMap<String, NativeRequestMeta>,
) -> Result<RapidHashSet<String>> {
    let mut verified = RapidHashSet::new();
    if sessions.is_empty() {
        return Ok(verified);
    }
    let escaped_node = escape_graphql_string(node_did);

    // 1. EvalTrial + EvalVerdict verification (for sessions evaluated by the eval harness).
    let trial_query = format!(
        r#"{{ EvalTrial(filter: {{ owner_node_did: {{ _eq: "{escaped_node}" }} }}) {{ trial_id session_id }} }}"#
    );
    if let Ok(trial_resp) = txn.execute(&trial_query).await {
        if let Ok(trial_rows) = extract_rows(&trial_resp, "EvalTrial") {
            let mut trial_to_session = RapidHashMap::new();
            for row in trial_rows {
                if let (Some(trial_id), Some(session_id)) = (
                    row.get("trial_id").and_then(Value::as_str),
                    row.get("session_id").and_then(Value::as_str),
                ) {
                    trial_to_session.insert(trial_id.to_owned(), session_id.to_owned());
                }
            }
            if !trial_to_session.is_empty() {
                let verdict_query = format!(
                    r#"{{ EvalVerdict(filter: {{ owner_node_did: {{ _eq: "{escaped_node}" }} }}) {{ trial_id outcome_kind }} }}"#
                );
                if let Ok(verdict_resp) = txn.execute(&verdict_query).await {
                    if let Ok(verdict_rows) = extract_rows(&verdict_resp, "EvalVerdict") {
                        let mut passed_trials = RapidHashSet::new();
                        let mut failed_trials = RapidHashSet::new();
                        for row in verdict_rows {
                            let Some(trial_id) = row.get("trial_id").and_then(Value::as_str) else {
                                continue;
                            };
                            let kind = row
                                .get("outcome_kind")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if kind == "passed" {
                                passed_trials.insert(trial_id.to_owned());
                            } else {
                                failed_trials.insert(trial_id.to_owned());
                            }
                        }
                        for trial_id in passed_trials {
                            if !failed_trials.contains(&trial_id) {
                                if let Some(session_id) = trial_to_session.get(&trial_id) {
                                    verified.insert(session_id.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. AgentMemoryOutcome verification (passed > 0 && passed == total linked by request_id).
    let mut request_to_session = RapidHashMap::new();
    for (session_id, meta) in native_meta {
        for req_id in &meta.request_ids {
            request_to_session.insert(req_id.clone(), session_id.clone());
        }
    }
    if !request_to_session.is_empty() {
        let agent_dids: BTreeSet<&str> = sessions.iter().map(|s| s.agent_did.as_str()).collect();
        for agent_did in agent_dids {
            let outcome_query = format!(
                r#"{{ AgentMemoryOutcome(filter: {{ agent_did: {{ _eq: "{}" }} }}) {{ request_id passed total }} }}"#,
                escape_graphql_string(agent_did)
            );
            if let Ok(resp) = txn.execute(&outcome_query).await {
                if let Ok(rows) = extract_rows(&resp, "AgentMemoryOutcome") {
                    for row in rows {
                        let passed = row.get("passed").and_then(Value::as_i64).unwrap_or(0);
                        let total = row.get("total").and_then(Value::as_i64).unwrap_or(0);
                        if passed > 0 && passed == total {
                            if let Some(req_id) = row.get("request_id").and_then(Value::as_str) {
                                if let Some(session_id) = request_to_session.get(req_id) {
                                    verified.insert(session_id.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(verified)
}

async fn load_session_canonical_messages(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Vec<Message>> {
    let requester_clause = match requester_did {
        Some(did) => format!(r#""{}""#, escape_graphql_string(did)),
        None => "null".to_owned(),
    };
    let query = format!(
        r#"{{ AgentMessage(filter: {{ node_did: {{ _eq: "{}" }}, session_id: {{ _eq: "{}" }}, requester_did: {{ _eq: {requester_clause} }} }}) {{ {AGENT_MESSAGE_FIELDS} }} }}"#,
        escape_graphql_string(node_did),
        escape_graphql_string(session_id),
    );
    let response = txn.execute(&query).await?;
    let raw_rows = extract_rows(&response, "AgentMessage")?;
    let mut headers: Vec<TranscriptMessageRow> = raw_rows
        .iter()
        .map(|row| decode_transcript_message_row(row).map_err(anyhow::Error::from))
        .collect::<Result<_>>()?;
    headers.sort_by(|left, right| {
        left.message
            .sequence
            .cmp(&right.message.sequence)
            .then_with(|| left.doc_id.cmp(&right.doc_id))
    });

    let mut reader = TxnCanonicalReader::new(txn, node_did, requester_did);
    reader.observe_headers(&headers);
    let mut messages = Vec::with_capacity(headers.len());
    for header in &headers {
        let (_canonical_header, message) =
            reader.load_message(&header.doc_id).await.with_context(|| {
                format!(
                    "reconstructing canonical AgentMessage {} in session {session_id}",
                    header.doc_id
                )
            })?;
        messages.push(message);
    }
    Ok(messages)
}

pub fn convert_messages(
    canonical: &[Message],
    include_tool_calls: bool,
    include_reasoning: bool,
) -> Vec<DatasetMessage> {
    let mut out = Vec::with_capacity(canonical.len());
    for message in canonical {
        match message {
            Message::System { content } => {
                if !content.trim().is_empty() {
                    out.push(DatasetMessage {
                        role: "system".to_owned(),
                        content: Some(content.clone()),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        reasoning: None,
                    });
                }
            }
            Message::User { content } => {
                let mut text_parts = Vec::new();
                let mut tool_messages = Vec::new();
                for part in content {
                    match part {
                        UserContent::Text(text) => {
                            if !text.text.trim().is_empty() {
                                text_parts.push(text.text.as_str());
                            }
                        }
                        UserContent::ToolResult(result) => {
                            if include_tool_calls {
                                let tool_text = result
                                    .content
                                    .iter()
                                    .map(|item| match item {
                                        ToolResultContent::Text(t) => t.text.as_str(),
                                        ToolResultContent::Image(_) => "[image]",
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                tool_messages.push(DatasetMessage {
                                    role: "tool".to_owned(),
                                    content: Some(tool_text),
                                    tool_calls: Vec::new(),
                                    tool_call_id: Some(
                                        result.call_id.clone().unwrap_or_else(|| result.id.clone()),
                                    ),
                                    reasoning: None,
                                });
                            }
                        }
                        UserContent::Image(_)
                        | UserContent::Audio(_)
                        | UserContent::Video(_)
                        | UserContent::Document(_) => {}
                    }
                }
                out.extend(tool_messages);
                if !text_parts.is_empty() {
                    out.push(DatasetMessage {
                        role: "user".to_owned(),
                        content: Some(text_parts.join("\n")),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        reasoning: None,
                    });
                }
            }
            Message::Assistant { content, .. } => {
                let mut text_parts = Vec::new();
                let mut reasoning_parts = Vec::new();
                let mut tool_calls = Vec::new();
                for part in content {
                    match part {
                        AssistantContent::Text(text) => {
                            if !text.text.trim().is_empty() {
                                text_parts.push(text.text.as_str());
                            }
                        }
                        AssistantContent::Reasoning(reasoning) => {
                            if include_reasoning {
                                for block in &reasoning.content {
                                    match block {
                                        ReasoningContent::Text { text, .. }
                                        | ReasoningContent::Summary(text) => {
                                            if !text.trim().is_empty() {
                                                reasoning_parts.push(text.as_str());
                                            }
                                        }
                                        ReasoningContent::Encrypted(_)
                                        | ReasoningContent::Redacted { .. } => {}
                                    }
                                }
                            }
                        }
                        AssistantContent::ToolCall(call) => {
                            if include_tool_calls {
                                let arguments = call.raw_arguments.clone().unwrap_or_else(|| {
                                    serde_json::to_string(&call.function.arguments)
                                        .unwrap_or_else(|_| "{}".to_owned())
                                });
                                tool_calls.push(DatasetToolCall {
                                    id: call.call_id.clone().unwrap_or_else(|| call.id.clone()),
                                    kind: "function".to_owned(),
                                    function: DatasetToolFunction {
                                        name: call.function.name.clone(),
                                        arguments,
                                    },
                                });
                            }
                        }
                        AssistantContent::Image(_) => {}
                    }
                }
                let content_text = if text_parts.is_empty() {
                    None
                } else {
                    Some(text_parts.join("\n"))
                };
                let reasoning_text = if reasoning_parts.is_empty() {
                    None
                } else {
                    Some(reasoning_parts.join("\n"))
                };
                if content_text.is_some() || !tool_calls.is_empty() || reasoning_text.is_some() {
                    out.push(DatasetMessage {
                        role: "assistant".to_owned(),
                        content: content_text,
                        tool_calls,
                        tool_call_id: None,
                        reasoning: reasoning_text,
                    });
                }
            }
        }
    }
    out
}

pub fn count_completed_turns(messages: &[DatasetMessage]) -> usize {
    let users = messages.iter().filter(|m| m.role == "user").count();
    let assistants = messages.iter().filter(|m| m.role == "assistant").count();
    users.min(assistants)
}

fn extract_rows<'a>(response: &'a Value, collection: &str) -> Result<&'a [Value]> {
    if let Some(errors) = response
        .get("errors")
        .and_then(Value::as_array)
        .filter(|errs| !errs.is_empty())
    {
        anyhow::bail!("{collection} query failed: {:?}", errors);
    }
    response
        .get("data")
        .and_then(|d| d.get(collection))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .with_context(|| format!("query response omitted {collection} rows"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_eligibility_matches_lean_model() {
        use gents_lean_vocab::families::observe_dataset_export_decide_session_eligibility as fam;
        fam::replay(|input: &fam::Input| {
            decide_session_eligibility(
                input.source_matches,
                input.is_archived,
                input.include_archived,
                input.meets_min_turns,
                input.only_verified,
                input.is_verified,
            )
        });
    }

    #[test]
    fn time_window_and_tag_filters_work() {
        assert!(matches_time_window(
            "2026-12-04T10:00:00Z",
            Some("2026-12-01"),
            Some("2026-12-04")
        ));
        assert!(!matches_time_window(
            "2026-11-30T23:59:59Z",
            Some("2026-12-01"),
            None
        ));
        assert!(!matches_time_window(
            "2026-12-05T00:00:00Z",
            None,
            Some("2026-12-04")
        ));
        assert!(matches_tags(
            &["Rust".to_owned(), "LoRA".to_owned()],
            &["rust".to_owned(), "lora".to_owned()]
        ));
        assert!(!matches_tags(
            &["Rust".to_owned()],
            &["rust".to_owned(), "python".to_owned()]
        ));
    }

    #[test]
    fn convert_messages_preserves_tool_calls_tool_results_and_optional_reasoning() {
        use gents_protocol::message::{Reasoning, ToolCall, ToolFunction};
        use serde_json::json;

        let canonical = vec![
            Message::user("Run cargo check in /Users/alice/gents"),
            Message::Assistant {
                id: None,
                request_id: None,
                content: vec![
                    AssistantContent::Reasoning(Reasoning::new("Checking workspace build first.")),
                    AssistantContent::text("Running cargo check now."),
                    AssistantContent::ToolCall(ToolCall::new(
                        "call-1".to_owned(),
                        ToolFunction::new("bash".to_owned(), json!({"cmd": "cargo check"})),
                    )),
                ],
            },
            Message::User {
                content: vec![UserContent::tool_result(
                    "call-1",
                    vec![ToolResultContent::text("Finished cleanly")],
                )],
            },
            Message::assistant("Build is green."),
        ];

        let with_tools = convert_messages(&canonical, true, false);
        assert_eq!(with_tools.len(), 4);
        assert_eq!(with_tools[0].role, "user");
        assert_eq!(with_tools[1].role, "assistant");
        assert!(with_tools[1].reasoning.is_none());
        assert_eq!(with_tools[1].tool_calls.len(), 1);
        assert_eq!(with_tools[1].tool_calls[0].function.name, "bash");
        assert_eq!(with_tools[2].role, "tool");
        assert_eq!(with_tools[2].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(with_tools[3].role, "assistant");
        assert_eq!(count_completed_turns(&with_tools), 1);

        let with_reasoning_no_tools = convert_messages(&canonical, false, true);
        assert_eq!(with_reasoning_no_tools.len(), 3);
        assert_eq!(
            with_reasoning_no_tools[1].reasoning.as_deref(),
            Some("Checking workspace build first.")
        );
        assert!(with_reasoning_no_tools[1].tool_calls.is_empty());
    }
}
