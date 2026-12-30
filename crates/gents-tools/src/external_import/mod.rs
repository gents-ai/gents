pub mod adapters;
#[cfg(test)]
mod bulk_tests;
pub mod chunking;
mod env_apply;
pub mod filter;
pub mod hooks;
#[cfg(test)]
mod load_tests;
mod session_apply;
pub mod tool;
pub mod types;
pub(crate) mod usage;
pub mod watermark;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use gents_store::config_client::ConfigAccess;

use filter::{decide_env_admission, decide_session_admission, AdmissionDecision};
use session_apply::{apply_one_session_resuming, record_errored_cursor, SessionApplyContext};
use types::{
    decision_reason, env_summary, preview_plan_digest, DiscoveredEnvItem, DiscoveredSession,
    ImportApplyReport, ImportOptions, ImportPreview, ImportRoots, PlannedSession, SkippedItem,
    SyncStatusReport,
};
use watermark::{
    compare_offset, compare_prefix_hash, decide_sync, load_agent_doc_id, load_all_node_cursors,
    load_cursors, CursorStatus, OffsetRelation, PrefixRelation, SyncAction,
};

pub use adapters::{
    discover_with_adapters, registered_adapters, DiscoveryContext, ExternalSourceAdapter,
};
pub use chunking::{
    search_session_chunks_in_txn, ChunkSearchScope, HybridChunkSearch, RequesterSessions,
    SessionChunkHit,
};
pub use hooks::{manage_hooks, HookAction, HookConfig, HookStatusEntry};
pub use tool::{external_import_tool, ExternalImportTool};
pub use types::{ExternalImportError, ExternalSource};

pub struct ImportTarget<'a> {
    pub node_did: &'a str,
    pub agent_did: &'a str,
    pub requester_did: Option<&'a str>,
}

struct EvaluatedPlan {
    env_admitted: Vec<DiscoveredEnvItem>,
    sessions_planned: Vec<(
        DiscoveredSession,
        Option<watermark::StoredCursor>,
        SyncAction,
    )>,
    unchanged_cursors: usize,
    warnings: Vec<String>,
    preview: ImportPreview,
}

pub struct ImportProgress {
    pub phase: &'static str,
    pub sessions_done: usize,
    pub sessions_total: usize,
    pub messages_written: usize,
    pub inference_calls_written: usize,
    pub chunks_indexed: usize,
    pub errors: usize,
}

fn parse_since_instant(raw: &str) -> Result<DateTime<Utc>, ExternalImportError> {
    let trimmed = raw.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(parsed.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        if let Some(dt) = date.and_hms_opt(0, 0, 0) {
            return Ok(dt.and_utc());
        }
    }
    Err(ExternalImportError::refused(format!(
        "invalid --since timestamp '{trimmed}'; expected RFC3339 (e.g. 2026-11-01T00:00:00Z) or YYYY-MM-DD"
    )))
}

async fn build_plan(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    roots: &ImportRoots,
    options: &ImportOptions,
) -> Result<EvaluatedPlan, ExternalImportError> {
    let since_instant = options
        .since
        .as_deref()
        .map(parse_since_instant)
        .transpose()?;
    let cursors = load_cursors(access, node_did, agent_did).await?;
    let node_did_owned = node_did.to_owned();
    let roots_cloned = roots.clone();
    let options_cloned = options.clone();
    let cursors_cloned = cursors.clone();
    let discovered = nuclei::task::spawn_blocking(move || {
        adapters::discover_all(
            &node_did_owned,
            &roots_cloned,
            &options_cloned,
            &cursors_cloned,
        )
    })
    .join()
    .await
    .map_err(|error| ExternalImportError::failed(&anyhow::anyhow!("{error}")))?;

    let mut env_admitted = Vec::new();
    let mut skipped = discovered.skipped;
    let mut warnings = discovered.warnings;

    for item in discovered.env_items {
        let decision = decide_env_admission(
            item.path_class,
            item.entry_kind,
            options.include_agents,
            options.include_missing_roots,
        );
        if decision == AdmissionDecision::Admit {
            env_admitted.push(item);
        } else {
            if decision == AdmissionDecision::SkipUnsupportedStdioMcp {
                if let types::EnvPayload::StdioMcpNotice { name, command } = &item.payload {
                    warnings.push(format!(
                        "stdio MCP '{name}' (command '{command}') skipped: core mcp-service supports HTTP/HTTPS endpoints only"
                    ));
                }
            }
            skipped.push(SkippedItem {
                source: item.source,
                kind: "env".to_owned(),
                path: item.source_path,
                reason: decision_reason(decision).to_owned(),
            });
        }
    }

    let mut sessions_planned = Vec::new();
    let mut active_planned = 0usize;
    let mut sessions_to_import = 0usize;
    let mut sessions_to_append = 0usize;
    let mut sessions_to_reindex = 0usize;
    let mut sessions_unchanged = discovered.unchanged_cursors;

    for session in discovered.sessions {
        if let Some(project_filter) = options.project_filter.as_deref() {
            let needle = project_filter.to_ascii_lowercase();
            let hay = session
                .project_path
                .as_deref()
                .or(session.repo_name.as_deref())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !hay.contains(&needle) {
                skipped.push(SkippedItem {
                    source: session.source,
                    kind: "session".to_owned(),
                    path: session.source_path,
                    reason: "project_filter".to_owned(),
                });
                continue;
            }
        }
        if let Some(since) = since_instant {
            let ended = DateTime::parse_from_rfc3339(&session.ended_at)
                .map(|dt| dt.with_timezone(&Utc))
                .ok();
            if ended.is_some_and(|instant| instant < since) {
                skipped.push(SkippedItem {
                    source: session.source,
                    kind: "session".to_owned(),
                    path: session.source_path,
                    reason: "before_since".to_owned(),
                });
                continue;
            }
        }
        let decision = decide_session_admission(
            session.path_class,
            !session.turns.is_empty(),
            options.include_tmp,
            options.include_sidechains,
            options.include_empty,
        );
        if decision != AdmissionDecision::Admit {
            skipped.push(SkippedItem {
                source: session.source,
                kind: "session".to_owned(),
                path: session.source_path,
                reason: decision_reason(decision).to_owned(),
            });
            continue;
        }

        let stored = cursors.get(&session.cursor_key).cloned();
        let (status, offset_rel, prefix_rel, options_changed) = match &stored {
            None => (
                CursorStatus::Absent,
                OffsetRelation::Unchanged,
                PrefixRelation::Diverged,
                false,
            ),
            Some(cursor) => {
                let offset = compare_offset(cursor.last_byte_offset, session.byte_len);
                let compare = |content: &str, prefix: Option<&str>| {
                    compare_prefix_hash(cursor.content_hash.as_deref(), offset, content, prefix)
                };
                let mut prefix = compare(
                    &session.content_hash,
                    session.prefix_hash_at_cursor.as_deref(),
                );
                if let (PrefixRelation::Diverged, Some(whole)) =
                    (prefix, &session.whole_file_digest)
                {
                    prefix = compare(&whole.content_hash, whole.prefix_hash_at_cursor.as_deref());
                }
                (
                    cursor.status,
                    offset,
                    prefix,
                    cursor.include_tool_outputs != options.include_tool_outputs,
                )
            }
        };
        let action = decide_sync(
            status,
            offset_rel,
            prefix_rel,
            options_changed,
            options.force,
        );
        if action != SyncAction::SkipUnchanged {
            if let Some(max) = options.max_sessions {
                if active_planned >= max {
                    skipped.push(SkippedItem {
                        source: session.source,
                        kind: "session".to_owned(),
                        path: session.source_path,
                        reason: "max_sessions_cap".to_owned(),
                    });
                    continue;
                }
            }
            active_planned += 1;
        }
        match action {
            SyncAction::ImportFull => sessions_to_import += 1,
            SyncAction::AppendIncremental => sessions_to_append += 1,
            SyncAction::ReindexInPlace | SyncAction::ReindexNewGeneration => {
                sessions_to_reindex += 1
            }
            SyncAction::SkipUnchanged => sessions_unchanged += 1,
        }
        sessions_planned.push((session, stored, action));
    }

    let env_summaries: Vec<_> = env_admitted.iter().map(env_summary).collect();
    let active_pairs: Vec<(&DiscoveredSession, SyncAction)> = sessions_planned
        .iter()
        .filter(|(_, _, action)| *action != SyncAction::SkipUnchanged)
        .map(|(session, _, action)| (session, *action))
        .collect();
    let planned_session_summaries: Vec<PlannedSession> = active_pairs
        .iter()
        .map(|(session, action)| PlannedSession {
            source: session.source,
            session_id: session.session_id.clone(),
            cursor_key: session.cursor_key.clone(),
            title: session.title.clone(),
            project_path: session.project_path.clone(),
            turn_count: session.turns.len(),
            sync_action: *action,
        })
        .collect();

    let digest = preview_plan_digest(&env_admitted, &active_pairs, options);
    let mut skipped_counts: BTreeMap<String, usize> = BTreeMap::new();
    for item in &skipped {
        *skipped_counts.entry(item.reason.clone()).or_default() += 1;
    }

    let preview = ImportPreview {
        digest,
        sources_scanned: options.sources.clone(),
        env_to_apply: env_summaries,
        sessions_to_import,
        sessions_to_append,
        sessions_to_reindex,
        sessions_unchanged,
        sample_sessions: planned_session_summaries.into_iter().take(20).collect(),
        skipped_counts,
        skipped_samples: skipped.iter().take(20).cloned().collect(),
        warnings: warnings.clone(),
    };

    Ok(EvaluatedPlan {
        env_admitted,
        sessions_planned,
        unchanged_cursors: discovered.unchanged_cursors,
        warnings,
        preview,
    })
}

pub async fn scan_and_preview(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    roots: &ImportRoots,
    options: &ImportOptions,
) -> Result<ImportPreview, ExternalImportError> {
    Ok(build_plan(access, node_did, agent_did, roots, options)
        .await?
        .preview)
}

pub async fn apply_import(
    access: &ConfigAccess,
    target: &ImportTarget<'_>,
    roots: &ImportRoots,
    options: &ImportOptions,
    expected_digest: Option<&str>,
) -> Result<ImportApplyReport, ExternalImportError> {
    apply_import_with_progress(access, target, roots, options, expected_digest, None).await
}

pub async fn apply_import_with_progress(
    access: &ConfigAccess,
    target: &ImportTarget<'_>,
    roots: &ImportRoots,
    options: &ImportOptions,
    expected_digest: Option<&str>,
    on_progress: Option<&(dyn Fn(&ImportProgress) + Send + Sync)>,
) -> Result<ImportApplyReport, ExternalImportError> {
    apply_bounded(
        access,
        target,
        roots,
        options,
        expected_digest,
        on_progress,
        SESSION_CONCURRENCY,
    )
    .await
}

// A single import can use one signing socket per active batch. Leave room
// for other writers under Defra's 32-connection signing limit.
const SESSION_CONCURRENCY: usize = 16;

async fn apply_bounded(
    access: &ConfigAccess,
    target: &ImportTarget<'_>,
    roots: &ImportRoots,
    options: &ImportOptions,
    expected_digest: Option<&str>,
    on_progress: Option<&(dyn Fn(&ImportProgress) + Send + Sync)>,
    session_concurrency: usize,
) -> Result<ImportApplyReport, ExternalImportError> {
    let plan = build_plan(access, target.node_did, target.agent_did, roots, options).await?;
    if let Some(expected) = expected_digest {
        if expected.trim() != plan.preview.digest {
            return Err(ExternalImportError::refused(format!(
                "preview digest mismatch: expected '{}' but current plan digest is '{}'; run preview again",
                expected.trim(),
                plan.preview.digest
            )));
        }
    }

    apply_plan(
        access,
        target,
        options,
        plan,
        on_progress,
        session_concurrency,
    )
    .await
}

/// Writes what `plan` found, against whatever the home holds by now.
async fn apply_plan(
    access: &ConfigAccess,
    target: &ImportTarget<'_>,
    options: &ImportOptions,
    plan: EvaluatedPlan,
    on_progress: Option<&(dyn Fn(&ImportProgress) + Send + Sync)>,
    session_concurrency: usize,
) -> Result<ImportApplyReport, ExternalImportError> {
    let agent_doc_id = load_agent_doc_id(access, target.node_did, target.agent_did).await?;

    let mut report = ImportApplyReport {
        digest: plan.preview.digest.clone(),
        skills_imported: 0,
        workspace_roots_imported: 0,
        mcp_services_imported: 0,
        agent_contexts_imported: 0,
        sessions_imported: 0,
        sessions_appended: 0,
        sessions_reindexed: 0,
        sessions_unchanged: plan.unchanged_cursors,
        messages_written: 0,
        inference_calls_written: 0,
        chunks_indexed: 0,
        skipped_counts: plan.preview.skipped_counts.clone(),
        warnings: plan.warnings,
        errors: Vec::new(),
    };

    if options.include_env && !plan.env_admitted.is_empty() {
        env_apply::apply_env_items(
            access,
            target.node_did,
            Some(target.agent_did),
            &plan.env_admitted,
            &mut report,
        )
        .await;
    }

    if options.include_history {
        use futures::stream::{self, StreamExt as _};
        let mut active_sessions = Vec::new();
        for (session, cursor, action) in plan.sessions_planned {
            if action == SyncAction::SkipUnchanged {
                report.sessions_unchanged += 1;
            } else {
                active_sessions.push((Arc::new(session), cursor, action));
            }
        }
        let total_active = active_sessions.len();
        if let Some(cb) = on_progress {
            cb(&ImportProgress {
                phase: "sessions",
                sessions_done: 0,
                sessions_total: total_active,
                messages_written: 0,
                inference_calls_written: 0,
                chunks_indexed: 0,
                errors: report.errors.len(),
            });
        }
        let session_ctx = SessionApplyContext {
            access,
            node_did: target.node_did,
            agent_did: target.agent_did,
            agent_doc_id: &agent_doc_id,
            requester_did: target.requester_did,
            include_tool_outputs: options.include_tool_outputs,
            archive_imported: options.archive_imported,
            share_with_archive_workers: options.share_with_archive_workers,
        };
        let session_ctx_ref = &session_ctx;
        let mut results = stream::iter(active_sessions.into_iter().map(
            |(session, cursor, action)| async move {
                let res = apply_one_session_resuming(
                    session_ctx_ref,
                    Arc::clone(&session),
                    cursor.as_ref(),
                    action,
                )
                .await;
                if let Err(ref error) = res {
                    record_errored_cursor(
                        session_ctx_ref,
                        &session,
                        cursor.as_ref(),
                        &format!("{error:#}"),
                    )
                    .await;
                }
                (session.session_id.clone(), action, res)
            },
        ))
        .buffer_unordered(session_concurrency);

        let mut done = 0usize;
        while let Some((session_id, action, outcome)) = results.next().await {
            done += 1;
            match outcome {
                Ok(outcome) => {
                    match action {
                        SyncAction::ImportFull => report.sessions_imported += 1,
                        SyncAction::AppendIncremental => report.sessions_appended += 1,
                        SyncAction::ReindexInPlace | SyncAction::ReindexNewGeneration => {
                            report.sessions_reindexed += 1
                        }
                        SyncAction::SkipUnchanged => {}
                    }
                    report.messages_written += outcome.messages_written;
                    report.inference_calls_written += outcome.inference_calls_written;
                    report.chunks_indexed += outcome.chunks_indexed;
                }
                Err(error) => {
                    report
                        .errors
                        .push(format!("session '{session_id}': {error:#}"));
                }
            }
            if let Some(cb) = on_progress {
                cb(&ImportProgress {
                    phase: "sessions",
                    sessions_done: done,
                    sessions_total: total_active,
                    messages_written: report.messages_written,
                    inference_calls_written: report.inference_calls_written,
                    chunks_indexed: report.chunks_indexed,
                    errors: report.errors.len(),
                });
            }
        }
    }

    Ok(report)
}

pub async fn sync_status(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<SyncStatusReport, ExternalImportError> {
    let cursors = load_all_node_cursors(access, node_did).await?;
    let mut by_source: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut latest: Option<String> = None;

    for cursor in &cursors {
        *by_source.entry(cursor.source.clone()).or_default() += 1;
        *by_status
            .entry(cursor.status.as_str().to_owned())
            .or_default() += 1;
        if let Some(ts) = cursor.imported_at.as_deref() {
            if latest.as_deref().is_none_or(|cur| ts > cur) {
                latest = Some(ts.to_owned());
            }
        }
    }

    Ok(SyncStatusReport {
        total_cursors: cursors.len(),
        by_source,
        by_status,
        latest_imported_at: latest,
    })
}
