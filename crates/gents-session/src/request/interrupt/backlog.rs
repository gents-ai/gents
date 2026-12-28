//! Stopping a selected backlog of pending automated requests (Lean
//! `RequestBacklog`).

use anyhow::{Context, Result};
use gents_documents::task_delivery::TriggerKind;
use gents_protocol::document_query::{
    fields::agent_request as fields, get, Direction, Filter, Query, Rendered, Selection,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::config_client::ConfigAccess;

use super::interrupt_before_claim_in_txn;
use crate::request::lifecycle::ExecutionOrigin;

/// Lean `RequestBacklog.StopStep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StopStep {
    Interrupt,
    Leave,
}

/// Lean `RequestBacklog.stopStep`.
pub(crate) fn stop_step(state: RequestLifecycleState) -> StopStep {
    match state {
        RequestLifecycleState::Pending => StopStep::Interrupt,
        _ => StopStep::Leave,
    }
}

/// Lean `RequestBacklog.Selection`, within one node.
#[derive(Debug, Clone, Copy)]
pub struct BacklogSelection<'a> {
    pub node_did: &'a str,
    pub trigger_id: Option<&'a str>,
    pub agent_did: Option<&'a str>,
}

impl BacklogSelection<'_> {
    pub fn pending_query(&self, refused: &[RefusedStop], limit: u64) -> Rendered {
        let mut query = Query::select(Selection::doc_id())
            .filter(Filter::eq(fields::NODE_DID, self.node_did))
            .filter(Filter::eq(
                fields::LIFECYCLE_STATE,
                RequestLifecycleState::Pending.as_str(),
            ))
            .filter(Filter::eq(
                fields::EXECUTION_ORIGIN,
                ExecutionOrigin::Scheduled.as_str(),
            ))
            .filter(Filter::any_of(
                fields::CAUSED_BY_TRIGGER_KIND,
                [TriggerKind::Event.as_str(), TriggerKind::Schedule.as_str()],
            ))
            .order_by(fields::CREATED_AT, Direction::Asc)
            .order_by(fields::DOC_ID, Direction::Asc)
            .limit(limit);
        if let Some(trigger) = self.trigger_id {
            query = query.filter(Filter::eq(fields::CAUSED_BY_TRIGGER_ID, trigger));
        }
        if let Some(agent) = self.agent_did {
            query = query.filter(Filter::eq(fields::AGENT_DID, agent));
        }
        if !refused.is_empty() {
            query = query.filter(Filter::none_of(
                fields::DOC_ID,
                refused.iter().map(|item| item.request_doc_id.as_str()),
            ));
        }
        query.render()
    }

    async fn page(
        &self,
        access: &ConfigAccess,
        refused: &[RefusedStop],
        limit: u64,
    ) -> Result<Vec<String>> {
        let query = self.pending_query(refused, limit);
        let response = access
            .execute_with_variables(&query.document, &query.variables)
            .await?;
        response["data"]["AgentRequest"]
            .as_array()
            .context("backlog query omitted rows")?
            .iter()
            .map(|row| {
                get(row, fields::DOC_ID)
                    .map(ToOwned::to_owned)
                    .context("backlog row omitted its physical identity")
            })
            .collect()
    }
}

/// A selected request whose stop failed.
#[derive(Debug)]
pub struct RefusedStop {
    pub request_doc_id: String,
    pub error: anyhow::Error,
}

#[derive(Debug, Default)]
pub struct BacklogStop {
    pub stopped: u64,
    pub refused: Vec<RefusedStop>,
    /// Whether pending requests are left that this run did not reach.
    pub more: bool,
}

/// One bounded selection, each request in its own transaction.
pub(crate) async fn stop_backlog(
    access: &ConfigAccess,
    selection: BacklogSelection<'_>,
    limit: u64,
) -> Result<BacklogStop> {
    let mut run = BacklogStop::default();
    for request_doc_id in selection.page(access, &[], limit).await? {
        match stop_pending(access, &request_doc_id, selection.node_did).await {
            Ok(StopStep::Interrupt) => run.stopped += 1,
            Ok(StopStep::Leave) => {}
            Err(error) => run.refused.push(RefusedStop {
                request_doc_id,
                error,
            }),
        }
    }
    run.more = !selection.page(access, &run.refused, 1).await?.is_empty();
    Ok(run)
}

async fn stop_pending(
    access: &ConfigAccess,
    request_doc_id: &str,
    node_did: &str,
) -> Result<StopStep> {
    let query = Query::select(
        Selection::new()
            .field(fields::REQUEST_ID)
            .field(fields::SESSION_ID)
            .field(fields::LIFECYCLE_STATE),
    )
    .filter(Filter::eq(fields::DOC_ID, request_doc_id))
    .filter(Filter::eq(fields::NODE_DID, node_did))
    .limit(1)
    .render();
    access
        .transact_signed_conflict_rebuild("interrupt.backlog", |txn| {
            let query = &query;
            Box::pin(async move {
                let response = txn.run(query).await?;
                let row = response["data"]["AgentRequest"]
                    .as_array()
                    .and_then(|rows| rows.first())
                    .context("selected request is no longer readable")?;
                let state = RequestLifecycleState::parse(
                    get(row, fields::LIFECYCLE_STATE)
                        .context("selected request omitted its state")?,
                )?;
                let step = stop_step(state);
                if step == StopStep::Interrupt {
                    interrupt_before_claim_in_txn(
                        txn,
                        state,
                        request_doc_id,
                        node_did,
                        get(row, fields::REQUEST_ID)
                            .context("selected request omitted its logical identity")?,
                        get(row, fields::SESSION_ID)
                            .context("selected request omitted its session")?,
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(step)
            })
        })
        .await
}

#[cfg(test)]
mod tests;
