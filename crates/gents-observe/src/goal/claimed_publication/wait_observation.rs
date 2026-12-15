use anyhow::{Context, Result};
use gents_protocol::output::{MessageBlock, MessagePublication, MessageRole};
use serde_json::Value;

use gents_protocol::tool_call::ToolCallState;
use gents_protocol::tool_names::{
    is_process_spawn_call_str, is_process_wait_call_str, PROCESS_TOOL_NAME,
};
use gents_session::session::tool_output_rows::{parse_process_command_str, ProcessCommand};
use gents_store::config_client::ConfigApplyTxn;

pub(super) enum WaitEvidence {
    Absent,
    Running,
    Invalid(anyhow::Error),
    Unavailable(anyhow::Error),
}

fn rows<'a>(response: &'a Value, name: &str) -> Result<&'a Vec<Value>> {
    response
        .get("data")
        .and_then(|data| data.get(name))
        .and_then(Value::as_array)
        .with_context(|| format!("Goal wait observation omitted {name} rows"))
}

fn required<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .with_context(|| format!("Goal wait observation omitted {field}"))
}

fn valid_argument_error(value: &Value) -> bool {
    value["failure_class"] == "argument_invalid"
        && value["ok"] == false
        && value["service_id"] == "process"
        && value["tool_name"] == PROCESS_TOOL_NAME
        && matches!(
            value["path"].as_str(),
            Some(
                "/" | "/handle"
                    | "/argv"
                    | "/argv/0"
                    | "/options"
                    | "/options/timeout_secs"
                    | "/options/timeout_ms"
            )
        )
        && value["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
        && value["retryable"] == false
}

/// Only the canonical bounded-timeout envelope says that the agent deliberately
/// waited for this exact handle while it was running.
fn timed_out_running_handle(result: &str, accepted_handle: &str) -> Result<bool> {
    let value: Value =
        serde_json::from_str(result).context("decode canonical wait_process result")?;
    if value["failure_class"] == "argument_invalid" {
        anyhow::ensure!(
            valid_argument_error(&value),
            "malformed canonical wait_process tool error"
        );
        return Ok(false);
    }
    anyhow::ensure!(
        value["tool_call_id"].as_str() == Some(accepted_handle)
            && value["await_mode"] == "background"
            && value["tool_name"]
                .as_str()
                .is_some_and(|name| !name.is_empty()),
        "canonical wait_process reply conflicts with accepted handle"
    );
    let status = value["status"]
        .as_str()
        .and_then(ToolCallState::from_persisted)
        .context("canonical wait_process reply has unknown status")?;
    let valid_result_shape = if status.is_terminal() {
        value["result"].is_string()
    } else {
        value["result"].is_null() || value["result"].is_string()
    };
    anyhow::ensure!(
        valid_result_shape,
        "canonical wait_process reply result conflicts with target state"
    );
    anyhow::ensure!(
        value["ok"] == (status == ToolCallState::Completed)
            && if status == ToolCallState::Completed {
                value["error"].is_null()
            } else {
                value["error"]["failure_class"] == "external"
            },
        "canonical wait_process reply conflicts with target state"
    );
    let reason = value["error"].get("reason").and_then(Value::as_str);
    if status == ToolCallState::Running && reason == Some("wait_timeout") {
        return Ok(true);
    }
    anyhow::ensure!(
        matches!(
            reason,
            Some("caller_interrupted" | "caller_deadline_exceeded" | "wait_timeout" | "terminal")
        ) || (status == ToolCallState::Completed && value["error"].is_null()),
        "canonical wait_process reply has unknown outcome"
    );
    Ok(false)
}

/// Re-read exact accepted wait controls and targets inside the transaction
/// that will CAS the Goal and publish its child.
pub(super) async fn observe_intentional_wait(
    txn: &ConfigApplyTxn<'_>,
    parent_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> WaitEvidence {
    match observe_waits(txn, parent_doc_id, node_did, session_id, requester_did).await {
        Ok(true) => WaitEvidence::Running,
        Ok(false) => WaitEvidence::Absent,
        Err(error) if gents_store::config_client::is_transaction_step_unavailable(&error) => {
            WaitEvidence::Unavailable(error)
        }
        Err(error) => WaitEvidence::Invalid(error),
    }
}

async fn observe_waits(
    txn: &ConfigApplyTxn<'_>,
    parent_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<bool> {
    let headers = gents_session::session::load_request_headers_in_txn(
        txn,
        session_id,
        node_did,
        requester_did,
        parent_doc_id,
    )
    .await?;
    let mut controls = std::collections::BTreeSet::new();
    for header in &headers {
        if header.message.role != MessageRole::Assistant
            || !matches!(
                &header.message.publication,
                MessagePublication::RequestExecution { .. }
            )
        {
            continue;
        }
        for block in &header.message.blocks {
            if let MessageBlock::ToolCall {
                tool_call_doc_id,
                name,
                ..
            } = block
            {
                if name == PROCESS_TOOL_NAME {
                    anyhow::ensure!(
                        controls.insert(tool_call_doc_id.clone()),
                        "duplicate accepted process physical binding"
                    );
                }
            }
        }
    }
    let mut running = false;
    for control_doc_id in controls {
        let accepted = gents_session::tool_call::query::result::load_tool_call_read_in_txn(
            txn,
            &control_doc_id,
            node_did,
            session_id,
            requester_did,
        )
        .await?;
        anyhow::ensure!(
            accepted.request_doc_id == parent_doc_id && accepted.tool_name == PROCESS_TOOL_NAME,
            "accepted process control crossed its physical parent"
        );
        if !is_process_wait_call_str(&accepted.tool_name, &accepted.arguments) {
            continue;
        }
        anyhow::ensure!(
            accepted.lifecycle_state.is_terminal(),
            "terminal Goal parent has an unsettled process wait control"
        );
        if accepted.lifecycle_state != ToolCallState::Completed {
            continue;
        }
        accepted
            .result
            .as_ref()
            .context("completed process wait lacks canonical invocation reply")?;
        let result = accepted
            .raw_result
            .as_deref()
            .context("completed process wait lacks exact raw invocation reply")?;
        let args = match parse_process_command_str(&accepted.arguments) {
            Ok(ProcessCommand::Wait(args)) => args,
            _ => {
                let value: Value = serde_json::from_str(result)
                    .context("decode canonical invalid wait arguments result")?;
                anyhow::ensure!(
                    valid_argument_error(&value),
                    "invalid accepted wait arguments lack canonical argument error"
                );
                continue;
            }
        };
        let handle = args.tool_call_id.trim();
        if handle.is_empty() {
            anyhow::ensure!(
                !timed_out_running_handle(result, handle)?,
                "empty wait handle cannot be a running timeout"
            );
            continue;
        }
        if !timed_out_running_handle(result, handle)? {
            continue;
        }
        let targets = {
            use gents_protocol::document_query::{
                fields::agent_tool_call as fields, session_scope, Filter, Query, Selection,
            };
            let rendered = Query::select(
                Selection::doc_id()
                    .field(fields::TOOL_CALL_ID)
                    .field(fields::REQUEST_DOC_ID)
                    .field(fields::TOOL_CALL_KEY)
                    .field(fields::LIFECYCLE_STATE)
                    .field(fields::STATUS)
                    .field(fields::AWAIT_MODE)
                    .field(fields::SPAWNED_BY_TOOL_CALL_DOC_ID),
            )
            .filter(
                session_scope(node_did, session_id, requester_did)
                    .and(Filter::eq(fields::TOOL_CALL_ID, handle)),
            )
            .limit(2)
            .render();
            txn.run(&rendered).await?
        };
        let targets = rows(&targets, "AgentToolCall")?;
        anyhow::ensure!(targets.len() <= 1, "ambiguous waited background handle");
        let Some(target) = targets.first() else {
            continue;
        };
        required(target, "_docID")?;
        anyhow::ensure!(
            required(target, "tool_call_id")? == handle && target["await_mode"] == "background",
            "waited target is not an authorized background tool"
        );
        let target_state = required(target, "lifecycle_state")?;
        let target_state = ToolCallState::from_persisted(target_state)
            .context("waited target has unknown lifecycle state")?;
        let spawn_parent_doc_id = required(target, "spawned_by_tool_call_doc_id")?;
        anyhow::ensure!(
            handle == format!("spawned:{spawn_parent_doc_id}")
                && required(target, "tool_call_key")?
                    == format!("{spawn_parent_doc_id}:spawned-background"),
            "spawned background handle conflicts with its physical parent"
        );
        let spawn_parent = gents_session::tool_call::query::result::load_tool_call_read_in_txn(
            txn,
            spawn_parent_doc_id,
            node_did,
            session_id,
            requester_did,
        )
        .await?;
        anyhow::ensure!(
            is_process_spawn_call_str(&spawn_parent.tool_name, &spawn_parent.arguments)
                && spawn_parent.request_doc_id == required(target, "request_doc_id")?,
            "spawned background lacks accepted process spawn parent"
        );
        let delivery_owed = target_state.is_terminal()
            && target["status"]
                .as_str()
                .is_some_and(|status| status.starts_with("completionPending"));
        if target_state == ToolCallState::Running || delivery_owed {
            running = true;
        }
    }
    Ok(running)
}

#[cfg(test)]
mod tests {
    use super::timed_out_running_handle;
    use serde_json::json;

    #[test]
    fn timed_out_running_handle_accepts_nonterminal_null_result_and_rejects_terminal_null() {
        let nonterminal = json!({
            "ok": false,
            "tool_call_id": "spawned:doc-1",
            "tool_name": "bash",
            "await_mode": "background",
            "status": "running",
            "preview": "building...",
            "preview_truncated": false,
            "result": null,
            "error": { "reason": "wait_timeout", "failure_class": "external" }
        })
        .to_string();
        assert!(timed_out_running_handle(&nonterminal, "spawned:doc-1").unwrap());

        let terminal_ok = json!({
            "ok": true,
            "tool_call_id": "spawned:doc-1",
            "tool_name": "bash",
            "await_mode": "background",
            "status": "completed",
            "result": "gents_exec: {\"ok\":true,\"exit_code\":0}\nstdout:\ndone\nstderr:\n(empty)",
            "error": null
        })
        .to_string();
        assert!(!timed_out_running_handle(&terminal_ok, "spawned:doc-1").unwrap());

        let terminal_null = json!({
            "ok": true,
            "tool_call_id": "spawned:doc-1",
            "tool_name": "bash",
            "await_mode": "background",
            "status": "completed",
            "result": null,
            "error": null
        })
        .to_string();
        assert!(timed_out_running_handle(&terminal_null, "spawned:doc-1").is_err());
    }
}
