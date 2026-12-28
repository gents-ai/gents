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
        if receipt.stopped == 0 && !receipt.refused.is_empty() {
            writeln!(
                output,
                "Selected requests are still pending, but refused requests filled this run's limit. Inspect or clear the refused requests, or raise --limit to reach the rest."
            )?;
        } else {
            writeln!(
                output,
                "Selected requests are still pending. Run the same command again to continue."
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use gents_protocol::operations::request::{BacklogStopReceipt, BacklogStopRefusal};

    use super::write_text;

    #[test]
    fn write_text_advises_continuing_when_run_made_progress() {
        let receipt = BacklogStopReceipt {
            node_did: "did:key:node".to_owned(),
            stopped: 2,
            refused: vec![],
            more: true,
        };
        let mut rendered = Vec::new();
        write_text(&mut rendered, &receipt).unwrap();
        let text = String::from_utf8(rendered).unwrap();
        assert_eq!(
            text,
            "stopped: 2\nSelected requests are still pending. Run the same command again to continue.\n"
        );
    }

    #[test]
    fn write_text_avoids_loop_advice_when_refusals_fill_limit() {
        let receipt = BacklogStopReceipt {
            node_did: "did:key:node".to_owned(),
            stopped: 0,
            refused: vec![BacklogStopRefusal {
                request_doc_id: "bae-1".to_owned(),
                reason: "selected request omitted its logical identity".to_owned(),
            }],
            more: true,
        };
        let mut rendered = Vec::new();
        write_text(&mut rendered, &receipt).unwrap();
        let text = String::from_utf8(rendered).unwrap();
        assert!(text.contains("stopped: 0\n"));
        assert!(
            text.contains("not stopped: bae-1  selected request omitted its logical identity\n")
        );
        assert!(text.contains("raise --limit"));
        assert!(!text.contains("Run the same command again to continue."));
    }
}
