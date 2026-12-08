use std::io::BufWriter;

use anyhow::{Context, Result};
use gents_observe::dataset_export::export_dataset;
use gents_observe::dataset_export::format::write_jsonl_rows;
use gents_observe::dataset_export::types::{DatasetExportOptions, ExportSource};
use gents_service::home_state::resolve_node_did;

use crate::cli::args::{ExportCommand, ExportDatasetArgs};
use crate::{print_json, resolve_config_access};

pub(crate) async fn dispatch(command: ExportCommand) -> Result<()> {
    match command {
        ExportCommand::Dataset(args) => dataset(args).await,
    }
}

async fn dataset(args: ExportDatasetArgs) -> Result<()> {
    let sources = args
        .sources
        .iter()
        .map(|src| ExportSource::parse(src))
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let (access, home_dir) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref())
        .await
        .context("resolving access for dataset export")?;
    let node_did = resolve_node_did(Some(&home_dir), args.node_did.as_deref())?;

    let options = DatasetExportOptions {
        sources,
        tags: args.tags,
        model: args.model,
        project: args.project,
        since: args.since,
        until: args.until,
        agent_did: args.agent,
        min_turns: args.min_turns,
        only_verified: args.only_verified,
        include_archived: !args.exclude_archived,
        include_reasoning: args.include_reasoning,
        include_tool_calls: !args.no_tool_calls,
        limit: args.limit,
        dry_run: args.dry_run,
    };

    let result = export_dataset(
        &access,
        &node_did,
        &options,
        args.out.as_deref(),
        args.dataset_card.as_deref(),
    )
    .await?;

    if !args.dry_run && args.out.is_none() {
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        write_jsonl_rows(&mut writer, &result.rows)?;
        eprintln!("{}", serde_json::to_string_pretty(&result.report)?);
    } else {
        print_json(&result.report)?;
    }

    Ok(())
}
