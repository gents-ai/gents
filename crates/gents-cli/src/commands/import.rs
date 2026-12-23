use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gents_service::home_state::resolve_node_did;
use gents_store::config_client::ConfigAccess;
use gents_tools::external_import::types::{ExternalSource, ImportOptions, ImportRoots};
use gents_tools::external_import::{
    apply_import_with_progress, manage_hooks, scan_and_preview, sync_status, HookAction,
    HookConfig, ImportProgress, ImportTarget,
};

use crate::cli::args::{
    ImportApplyArgs, ImportCommand, ImportCommonArgs, ImportHookCommand, ImportRunArgs,
    ImportStatusArgs,
};
use crate::{print_json, resolve_config_access};

pub(crate) async fn dispatch(command: ImportCommand) -> Result<()> {
    match command {
        ImportCommand::Preview(args) => preview(args).await,
        ImportCommand::Apply(args) => apply(args, false).await,
        ImportCommand::Sync(args) => apply(args, true).await,
        ImportCommand::Status(args) => status(args).await,
        ImportCommand::Hook { command } => hook(command),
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
    if let Some(dir) = &common.grok_dir {
        roots.grok_dir = Some(dir.clone());
    }
    if let Some(dir) = &common.omp_dir {
        roots.omp_dir = Some(dir.clone());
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
        share_with_archive_workers: common.share_with_archive_workers,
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
    let agent_did = match args.agent.as_deref() {
        Some(did) => did.to_owned(),
        None => resolve_default_agent_did(&access, &node_did).await?,
    };
    let roots = build_roots(&args.common);
    let options = build_options(&args.common, false)?;
    let report = scan_and_preview(&access, &node_did, &agent_did, &roots, &options).await?;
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
                "[import] {}/{} sessions | {} msgs | {} calls | {} chunks | {:.1} sess/s | {} errs",
                progress.sessions_done,
                progress.sessions_total,
                progress.messages_written,
                progress.inference_calls_written,
                progress.chunks_indexed,
                rate,
                progress.errors,
            );
        }
    };
    let target = ImportTarget {
        node_did: &node_did,
        agent_did: &agent_did,
        requester_did: requester_did.as_deref(),
    };
    let report = apply_import_with_progress(
        &access,
        &target,
        &roots,
        &options,
        args.digest.as_deref(),
        Some(&on_progress),
    )
    .await?;
    print_json(&report)?;
    if !report.errors.is_empty() {
        anyhow::bail!(
            "external import completed with {} error(s); inspect the JSON report above",
            report.errors.len()
        );
    }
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

fn hook(command: ImportHookCommand) -> Result<()> {
    let (action, args) = match command {
        ImportHookCommand::Install(args) => (HookAction::Install, args),
        ImportHookCommand::Status(args) => (HookAction::Status, args),
        ImportHookCommand::Remove(args) => (HookAction::Remove, args),
    };
    let sources = parse_hook_targets(&args.targets)?;
    let mut roots = ImportRoots::from_user_home();
    if let Some(dir) = &args.claude_dir {
        roots.claude_dir = Some(dir.clone());
    }
    if let Some(dir) = &args.codex_dir {
        roots.codex_dir = Some(dir.clone());
    }
    if let Some(dir) = &args.grok_dir {
        roots.grok_dir = Some(dir.clone());
    }
    let config = HookConfig {
        gents_bin: args.gents_bin,
        home: args.home,
        force: args.force,
    };
    let report = manage_hooks(action, &sources, &roots, &config)?;
    print_json(&report)?;
    Ok(())
}

fn parse_hook_targets(raw: &[String]) -> Result<Vec<ExternalSource>> {
    let default_sources = vec![
        ExternalSource::Claude,
        ExternalSource::Codex,
        ExternalSource::Grok,
    ];
    if raw.is_empty()
        || raw
            .iter()
            .any(|item| item.trim().eq_ignore_ascii_case("all"))
    {
        return Ok(default_sources);
    }
    let mut parsed = Vec::with_capacity(raw.len());
    for item in raw {
        let src = ExternalSource::parse(item)?;
        if !parsed.contains(&src) {
            parsed.push(src);
        }
    }
    Ok(parsed)
}

async fn resolve_default_agent_did(access: &ConfigAccess, node_did: &str) -> Result<String> {
    let node_did_owned = node_did.to_owned();
    let selected = access
        .transact_readonly("import.default_agent", |txn| {
            let node_did = node_did_owned.clone();
            Box::pin(
                async move { gents_documents::load_default_agent_did_in_txn(txn, &node_did).await },
            )
        })
        .await?;
    selected.context(
        "no default agent selected on this node; pass --agent <AGENT_DID> or select a default agent first",
    )
}
