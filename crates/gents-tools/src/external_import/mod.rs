//! Import local environment configuration and conversation history from
//! `~/.claude`, `~/.codex`, and `~/.gemini/antigravity-cli` into Gents.
//!
//! Environment items reuse existing core document owners (`Skill`,
//! `WorkspaceRoot`, `mcp-service`, `AgentContext`). Conversations land natively
//! in `AgentSession` + `AgentMessage` + `AgentOutputSegment` and are indexed
//! into `SessionSearchChunk` (256-dim DiskANN + BM25 RRF using the bundled
//! `gents-memory-embed` model), with watermarks tracked in
//! `ExternalImportCursor` for idempotent re-runs and incremental sync.

pub mod adapters;
pub mod chunking;
mod env_apply;
pub mod filter;
mod session_apply;
pub mod tool;
pub mod types;
pub mod watermark;

use std::collections::BTreeMap;

use gents_store::config_client::ConfigAccess;

use filter::{decide_env_admission, decide_session_admission, AdmissionDecision};
use types::{
    decision_reason, env_summary, preview_json_digest, DiscoveredEnvItem, DiscoveredSession,
    ImportApplyReport, ImportOptions, ImportPreview, ImportRoots, PlannedSession, SkippedItem,
    SyncStatusReport,
};
use watermark::{
    compare_hash, compare_offset, decide_sync, load_cursors, CursorStatus, SyncAction,
};

pub use chunking::{search_session_chunks_in_txn, HybridChunkSearch, SessionChunkHit};
pub use tool::{external_import_tool, ExternalImportTool};
pub use types::{ExternalImportError, ExternalSource};

struct EvaluatedPlan {
    env_admitted: Vec<DiscoveredEnvItem>,
    sessions_planned: Vec<(
        DiscoveredSession,
        Option<watermark::StoredCursor>,
        SyncAction,
    )>,
    unchanged_cursors: usize,
    skipped: Vec<SkippedItem>,
    warnings: Vec<String>,
    preview: ImportPreview,
}

pub struct ImportProgress {
    pub phase: &'static str,
    pub sessions_done: usize,
    pub sessions_total: usize,
    pub messages_written: usize,
    pub chunks_indexed: usize,
    pub errors: usize,
}

async fn build_plan(
    access: &ConfigAccess,
    node_did: &str,
    roots: &ImportRoots,
    options: &ImportOptions,
    parse_limit: Option<usize>,
) -> Result<EvaluatedPlan, ExternalImportError> {
    let cursors = load_cursors(access, node_did).await?;
    let roots_cloned = roots.clone();
    let options_cloned = options.clone();
    let cursors_cloned = cursors.clone();
    let discovered = tokio::task::spawn_blocking(move || {
        adapters::discover_all(&roots_cloned, &options_cloned, &cursors_cloned, parse_limit)
    })
    .await
    .map_err(|error| ExternalImportError::failed(&error.into()))?;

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
        if let Some(since) = options.since.as_deref() {
            if session.ended_at.as_str() < since {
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
        let (status, offset_rel, hash_rel) = match &stored {
            None => (
                CursorStatus::Absent,
                watermark::OffsetRelation::Unchanged,
                watermark::HashRelation::Changed,
            ),
            Some(cursor) => (
                cursor.status,
                compare_offset(cursor.last_byte_offset, session.byte_len),
                compare_hash(cursor.content_hash.as_deref(), &session.content_hash),
            ),
        };
        let action = decide_sync(status, offset_rel, hash_rel, options.force);
        match action {
            SyncAction::ImportFull => sessions_to_import += 1,
            SyncAction::AppendIncremental => sessions_to_append += 1,
            SyncAction::ReindexFull => sessions_to_reindex += 1,
            SyncAction::SkipUnchanged => sessions_unchanged += 1,
        }
        if action != SyncAction::SkipUnchanged {
            if let Some(max) = options.max_sessions {
                let active_planned = sessions_planned
                    .iter()
                    .filter(|(_, _, planned_action)| *planned_action != SyncAction::SkipUnchanged)
                    .count();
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
        }
        sessions_planned.push((session, stored, action));
    }

    let env_summaries: Vec<_> = env_admitted.iter().map(env_summary).collect();
    let planned_session_summaries: Vec<PlannedSession> = sessions_planned
        .iter()
        .filter(|(_, _, action)| *action != SyncAction::SkipUnchanged)
        .map(|(session, _, action)| PlannedSession {
            source: session.source,
            session_id: session.session_id.clone(),
            cursor_key: session.cursor_key.clone(),
            title: session.title.clone(),
            project_path: session.project_path.clone(),
            turn_count: session.turns.len(),
            sync_action: *action,
        })
        .collect();

    let digest = preview_json_digest(&env_summaries, &planned_session_summaries, options);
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
        skipped,
        warnings,
        preview,
    })
}

pub async fn scan_and_preview(
    access: &ConfigAccess,
    node_did: &str,
    roots: &ImportRoots,
    options: &ImportOptions,
) -> Result<ImportPreview, ExternalImportError> {
    Ok(build_plan(access, node_did, roots, options, None)
        .await?
        .preview)
}

#[allow(clippy::too_many_arguments)]
pub async fn apply_import(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    requester_did: Option<&str>,
    roots: &ImportRoots,
    options: &ImportOptions,
    expected_digest: Option<&str>,
) -> Result<ImportApplyReport, ExternalImportError> {
    apply_import_with_progress(
        access,
        node_did,
        agent_did,
        requester_did,
        roots,
        options,
        expected_digest,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn apply_import_with_progress(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    requester_did: Option<&str>,
    roots: &ImportRoots,
    options: &ImportOptions,
    expected_digest: Option<&str>,
    on_progress: Option<&(dyn Fn(&ImportProgress) + Send + Sync)>,
) -> Result<ImportApplyReport, ExternalImportError> {
    let parse_limit =
        if expected_digest.is_none() && options.project_filter.is_none() && options.since.is_none()
        {
            options.max_sessions
        } else {
            None
        };
    let plan = build_plan(access, node_did, roots, options, parse_limit).await?;
    if let Some(expected) = expected_digest {
        if expected.trim() != plan.preview.digest {
            return Err(ExternalImportError::refused(format!(
                "preview digest mismatch: expected '{}' but current plan digest is '{}'; run preview again",
                expected.trim(),
                plan.preview.digest
            )));
        }
    }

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
        chunks_indexed: 0,
        skipped_counts: plan.preview.skipped_counts.clone(),
        warnings: plan.warnings,
        errors: Vec::new(),
    };
    let _ = &plan.skipped;

    if options.include_env && !plan.env_admitted.is_empty() {
        env_apply::apply_env_items(
            access,
            node_did,
            Some(agent_did),
            &plan.env_admitted,
            &mut report,
        )
        .await;
    }

    if options.include_history {
        use futures::stream::{self, StreamExt as _};
        const SESSION_CONCURRENCY: usize = 10;
        let mut active_sessions = Vec::new();
        for (session, cursor, action) in plan.sessions_planned {
            if action == SyncAction::SkipUnchanged {
                report.sessions_unchanged += 1;
            } else {
                active_sessions.push((session, cursor, action));
            }
        }
        let total_active = active_sessions.len();
        if let Some(cb) = on_progress {
            cb(&ImportProgress {
                phase: "sessions",
                sessions_done: 0,
                sessions_total: total_active,
                messages_written: 0,
                chunks_indexed: 0,
                errors: report.errors.len(),
            });
        }
        let mut results = stream::iter(active_sessions.into_iter().map(
            |(session, cursor, action)| async move {
                let session_id = session.session_id.clone();
                let res = session_apply::apply_one_session(
                    access,
                    node_did,
                    agent_did,
                    requester_did,
                    &session,
                    cursor.as_ref(),
                    action,
                    options.archive_imported,
                )
                .await;
                (session_id, action, res)
            },
        ))
        .buffer_unordered(SESSION_CONCURRENCY);

        let mut done = 0usize;
        while let Some((session_id, action, outcome)) = results.next().await {
            done += 1;
            match outcome {
                Ok(outcome) => {
                    match action {
                        SyncAction::ImportFull => report.sessions_imported += 1,
                        SyncAction::AppendIncremental => report.sessions_appended += 1,
                        SyncAction::ReindexFull => report.sessions_reindexed += 1,
                        SyncAction::SkipUnchanged => {}
                    }
                    report.messages_written += outcome.messages_written;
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
    let cursors = load_cursors(access, node_did).await?;
    let mut by_source: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut latest: Option<String> = None;

    for cursor in cursors.values() {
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
