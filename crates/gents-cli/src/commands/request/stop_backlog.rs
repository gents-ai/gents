use std::io::Write;

use anyhow::Result;
use gents_protocol::operations::request::{BacklogStopInput, BacklogStopReceipt};
use gents_service::home_state::{resolve_graphql_endpoint, resolve_node_did};
use gents_store::config_client::ConfigAccess;

use crate::cli::args::RequestStopBacklogArgs;
use crate::cli::output_format::OutputFormat;
use crate::operation_failure::OperationFailure;
use crate::print_json;

pub(super) async fn request_stop_backlog(args: RequestStopBacklogArgs) -> Result<()> {
    let output = args.output.ensure_supported(
        "utils debug request stop-backlog",
        &[OutputFormat::Text, OutputFormat::Json],
    )?;
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let node_did = resolve_node_did(args.home.as_deref(), args.node_did.as_deref())?;
    let receipt = gents_session::operations::request::stop_backlog(
        &ConfigAccess::Graphql(graphql),
        BacklogStopInput {
            node_did,
            trigger_id: args.trigger_id,
            agent_did: args.agent_did,
            limit: args.limit,
        },
    )
    .await
    .map_err(OperationFailure::from)?;
    match output {
        OutputFormat::Json => print_json(&serde_json::to_value(&receipt)?),
        _ => write_text(&mut std::io::stdout().lock(), &receipt),
    }
}

fn write_text(output: &mut impl Write, receipt: &BacklogStopReceipt) -> Result<()> {
    writeln!(output, "stopped: {}", receipt.stopped)?;
    for refused in &receipt.refused {
        writeln!(
            output,
            "not stopped: {}  {}",
            refused.request_doc_id, refused.reason
        )?;
    }
    if receipt.more {
        writeln!(
            output,
            "Selected requests are still pending. Run the same command again to continue."
        )?;
    }
    Ok(())
}
