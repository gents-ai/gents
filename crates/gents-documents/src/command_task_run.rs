//! Runtime writes on governed `CommandTaskRun` documents, authenticated as the
//! hosting Node (`runtime_writer`).

use anyhow::{bail, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;

#[cfg(feature = "embedded-node")]
use super::{CommandRun, CommandRunState};

/// Verifies that an `update_CommandTaskRun` response actually updated the
/// expected single document (protecting against ACP-filtered 0-row mutations).
pub fn ensure_single_updated_command_task_run(
    response: &serde_json::Value,
    expected_doc_id: &str,
    operation: &str,
) -> Result<()> {
    let rows = response
        .get("data")
        .and_then(|data| data.get("update_CommandTaskRun"))
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if rows.len() != 1
        || rows[0].get("_docID").and_then(serde_json::Value::as_str) != Some(expected_doc_id)
    {
        bail!(
            "{operation} expected 1 updated CommandTaskRun ({expected_doc_id}), got {} rows",
            rows.len()
        );
    }
    Ok(())
}

/// Records a manual command Task's execution state on its `CommandTaskRun`
/// document, authenticated as the hosting runtime (`runtime_writer`).
#[cfg(feature = "embedded-node")]
pub async fn record_manual_command_run(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    run_doc_id: &str,
    run: &CommandRun,
) -> Result<()> {
    use gents_protocol::document_query::{fields::command_task_run as fields, Input, Update};
    let actor = identity::Did::new(node_did)?;
    let mut input = Input::new()
        .set(fields::STATE, run.state.as_str())
        .set(fields::STARTED_AT, &run.started_at);
    if let Some(code) = run.exit_code {
        input = input.set(fields::EXIT_CODE, code);
    }
    if let Some(tail) = &run.output_tail {
        input = input.set(fields::OUTPUT_TAIL, tail);
    }
    if let Some(finished_at) = &run.finished_at {
        input = input.set(fields::FINISHED_AT, finished_at);
    }
    let rendered = Update::doc(run_doc_id, input).render();
    let expected = run_doc_id.to_owned();
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        Some(actor),
        "document.record_manual_command_run",
        |txn| {
            let rendered = rendered.clone();
            let expected = expected.clone();
            Box::pin(async move {
                let response = txn
                    .execute_with_variables(&rendered.document, &rendered.variables)
                    .await?;
                ensure_single_updated_command_task_run(
                    &response,
                    &expected,
                    "record_manual_command_run",
                )?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await?;
    Ok(())
}

/// Marks a manual `CommandTaskRun` document failed with `error`, authenticated
/// as the hosting runtime (`runtime_writer`).
#[cfg(feature = "embedded-node")]
pub async fn fail_manual_command_run(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    run_doc_id: &str,
    error: &str,
    finished_at: &str,
) -> Result<()> {
    use gents_protocol::document_query::{fields::command_task_run as fields, Input, Update};
    let actor = identity::Did::new(node_did)?;
    let rendered = Update::doc(
        run_doc_id,
        Input::new()
            .set(fields::STATE, CommandRunState::Failed.as_str())
            .set(fields::ERROR, error)
            .set(fields::FINISHED_AT, finished_at),
    )
    .render();
    let expected = run_doc_id.to_owned();
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        Some(actor),
        "document.fail_manual_command_run",
        |txn| {
            let rendered = rendered.clone();
            let expected = expected.clone();
            Box::pin(async move {
                let response = txn
                    .execute_with_variables(&rendered.document, &rendered.variables)
                    .await?;
                ensure_single_updated_command_task_run(
                    &response,
                    &expected,
                    "fail_manual_command_run",
                )?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await?;
    Ok(())
}
