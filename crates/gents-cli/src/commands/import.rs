use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gents_protocol::document_query::{
    fields::{agent, default_agent_selection},
    Filter, Query, Selection,
};
use gents_service::home_state::resolve_node_did;
use gents_store::config_client::ConfigAccess;
use gents_tools::external_import::types::{ExternalSource, ImportOptions, ImportRoots};
use gents_tools::external_import::{
    apply_import_with_progress, scan_and_preview, sync_status, ImportProgress,
};
use serde_json::Value;

use crate::cli::args::{
    ImportApplyArgs, ImportCommand, ImportCommonArgs, ImportRunArgs, ImportStatusArgs,
};
use crate::{print_json, resolve_config_access};

pub(crate) async fn dispatch(command: ImportCommand) -> Result<()> {
    match command {
        ImportCommand::Preview(args) => preview(args).await,
        ImportCommand::Apply(args) => apply(args, false).await,
        ImportCommand::Sync(args) => apply(args, true).await,
        ImportCommand::Status(args) => status(args).await,
    }
}

fn build_roots(common: &ImportCommonArgs) -> ImportRoots {
    let mut roots = ImportRoots::from_user_home();
    if let Some(dir) = &common.claude_dir {
        roots.claude_dir = Some(dir.clone());
    }
    if let Some(file) = &common.claude_json {
        roots.claude_json = Some(file.clone());
    }
    if let Some(dir) = &common.codex_dir {
        roots.codex_dir = Some(dir.clone());
    }
    if let Some(dir) = &common.agy_dir {
        roots.agy_dir = Some(dir.clone());
    }
    if let Some(dir) = &common.gemini_config_dir {
        roots.gemini_config_dir = Some(dir.clone());
    }
    roots
}

fn build_options(common: &ImportCommonArgs, sync_mode: bool) -> Result<ImportOptions> {
    let sources = if common.sources.is_empty() {
        ExternalSource::ALL.to_vec()
    } else {
        common
            .sources
            .iter()
            .map(|src| ExternalSource::parse(src))
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let (include_env, include_history) = if common.env_only {
        (true, false)
    } else if common.history_only || sync_mode {
        (false, true)
    } else {
        (true, true)
    };
    Ok(ImportOptions {
        sources,
        include_env,
        include_history,
        include_tmp: common.include_tmp,
        include_sidechains: common.include_sidechains,
        include_empty: common.include_empty,
        include_agents: common.include_agents,
        include_missing_roots: common.include_missing_roots,
        include_tool_outputs: common.include_tool_outputs,
        archive_imported: !common.unarchived,
        force: common.force,
        project_filter: common.project.clone(),
        since: common.since.clone(),
        max_sessions: common.max_sessions,
    })
}

async fn preview(args: ImportRunArgs) -> Result<()> {
    let (access, home_dir) =
        resolve_config_access(args.common.home.as_deref(), args.common.graphql.as_deref())
            .await
            .context("resolving access for import preview")?;
    let node_did = resolve_node_did(Some(&home_dir), args.common.node_did.as_deref())?;
    let roots = build_roots(&args.common);
    let options = build_options(&args.common, false)?;
    let report = scan_and_preview(&access, &node_did, &roots, &options).await?;
    print_json(&report)?;
    Ok(())
}

async fn apply(args: ImportApplyArgs, sync_mode: bool) -> Result<()> {
    let (access, home_dir) =
        resolve_config_access(args.common.home.as_deref(), args.common.graphql.as_deref())
            .await
            .context("resolving access for import apply")?;
    let node_did = resolve_node_did(Some(&home_dir), args.common.node_did.as_deref())?;
    let agent_did = match args.agent.as_deref() {
        Some(did) => did.to_owned(),
        None => resolve_default_agent_did(&access, &node_did).await?,
    };
    let requester_did = access.actor_did();
    let roots = build_roots(&args.common);
    let options = build_options(&args.common, sync_mode)?;
    let started = Instant::now();
    let last_emit = Mutex::new(
        started
            .checked_sub(Duration::from_secs(1))
            .unwrap_or(started),
    );
    let on_progress = |progress: &ImportProgress| {
        if progress.sessions_total == 0 {
            return;
        }
        let now = Instant::now();
        let is_boundary =
            progress.sessions_done == 0 || progress.sessions_done == progress.sessions_total;
        let should_emit = if is_boundary {
            true
        } else if let Ok(mut guard) = last_emit.lock() {
            if now.duration_since(*guard) >= Duration::from_millis(500) {
                *guard = now;
                true
            } else {
                false
            }
        } else {
            false
        };
        if should_emit {
            let elapsed = now.duration_since(started).as_secs_f64().max(0.001);
            let rate = progress.sessions_done as f64 / elapsed;
            eprintln!(
                "[import] {}/{} sessions | {} msgs | {} chunks | {:.1} sess/s | {} errs",
                progress.sessions_done,
                progress.sessions_total,
                progress.messages_written,
                progress.chunks_indexed,
                rate,
                progress.errors,
            );
        }
    };
    let report = apply_import_with_progress(
        &access,
        &node_did,
        &agent_did,
        requester_did.as_deref(),
        &roots,
        &options,
        args.digest.as_deref(),
        Some(&on_progress),
    )
    .await?;
    print_json(&report)?;
    Ok(())
}

async fn status(args: ImportStatusArgs) -> Result<()> {
    let (access, home_dir) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref())
        .await
        .context("resolving access for import status")?;
    let node_did = resolve_node_did(Some(&home_dir), args.node_did.as_deref())?;
    let report = sync_status(&access, &node_did).await?;
    print_json(&report)?;
    Ok(())
}

async fn resolve_default_agent_did(access: &ConfigAccess, node_did: &str) -> Result<String> {
    let node_did_owned = node_did.to_owned();
    let selected = access
        .transact_readonly("import.default_agent", |txn| {
            let node_did = node_did_owned.clone();
            Box::pin(async move {
                let query = Query::select(Selection::owned("default_agent_did"))
                    .filter(Filter::eq(default_agent_selection::NODE_DID, &node_did))
                    .limit(1)
                    .render();
                let res = txn
                    .execute_with_variables(&query.document, &query.variables)
                    .await?;
                if let Some(did) = res
                    .pointer("/data/DefaultAgentSelection/0/default_agent_did")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    return Ok::<Option<String>, anyhow::Error>(Some(did.to_owned()));
                }
                let fallback = Query::select(Selection::owned("agent_did"))
                    .filter(Filter::eq(agent::NODE_DID, &node_did))
                    .limit(1)
                    .render();
                let res = txn
                    .execute_with_variables(&fallback.document, &fallback.variables)
                    .await?;
                Ok(res
                    .pointer("/data/Agent/0/agent_did")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned))
            })
        })
        .await?;
    selected.context(
        "no default agent found on this node; pass --agent <AGENT_DID> or run `gents init` first",
    )
}
