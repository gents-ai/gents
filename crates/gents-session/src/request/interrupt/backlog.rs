//! Stopping a selected backlog of pending automated requests (Lean
//! `RequestBacklog`).

use anyhow::{Context, Result};
use gents_protocol::document_query::{
    fields::agent_request as fields, get, Direction, Filter, Query, Selection,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::config_client::ConfigAccess;

use super::interrupt_before_claim_in_txn;
use crate::request::lifecycle::ExecutionOrigin;

/// The kinds of trigger that fire without a person.
const AUTOMATIC_TRIGGER_KINDS: [&str; 2] = ["event", "schedule"];

const PAGE: u64 = 100;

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
    /// Lean `RequestBacklog.Selection.named`.
    pub fn named(&self) -> bool {
        self.trigger_id.is_some() || self.agent_did.is_some()
    }

    /// Lean `RequestBacklog.Selection.selects`, of the requests still pending.
    fn pending(&self) -> Filter<gents_protocol::document_query::fields::agent_request::Doc> {
        let mut filter = Filter::eq(fields::NODE_DID, self.node_did)
            .and(Filter::eq(
                fields::LIFECYCLE_STATE,
                RequestLifecycleState::Pending.as_str(),
            ))
            .and(Filter::eq(
                fields::EXECUTION_ORIGIN,
                ExecutionOrigin::Scheduled.as_str(),
            ))
            .and(Filter::any_of(
                fields::CAUSED_BY_TRIGGER_KIND,
                AUTOMATIC_TRIGGER_KINDS,
            ));
        if let Some(trigger_id) = self.trigger_id {
            filter = filter.and(Filter::eq(fields::CAUSED_BY_TRIGGER_ID, trigger_id));
        }
        if let Some(agent_did) = self.agent_did {
            filter = filter.and(Filter::eq(fields::AGENT_DID, agent_did));
        }
        filter
    }

    async fn page(&self, access: &ConfigAccess, skip: u64, limit: u64) -> Result<Vec<String>> {
        let query = Query::select(Selection::doc_id())
            .filter(self.pending())
            .order_by(fields::CREATED_AT, Direction::Asc)
            .order_by(fields::DOC_ID, Direction::Asc)
            .offset(skip)
            .limit(limit)
            .render();
        let response = access.read(&query).await?;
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

/// A selected request the store refused to interrupt; it is still pending.
#[derive(Debug)]
pub struct RefusedStop {
    pub request_doc_id: String,
    pub error: anyhow::Error,
}

#[derive(Debug, Default)]
pub struct BacklogStop {
    pub stopped: u64,
    pub refused: Vec<RefusedStop>,
    /// Whether selected requests are still pending.
    pub more: bool,
}

/// Interrupts up to `limit` selected requests, oldest first, each in its own
/// transaction (Lean `RequestBacklog.run`). A refused request is passed over
/// and counts towards the limit, so one that cannot be written neither hides
/// the rest nor unbounds the run.
pub async fn stop_backlog(
    access: &ConfigAccess,
    selection: BacklogSelection<'_>,
    limit: u64,
) -> Result<BacklogStop> {
    let mut run = BacklogStop::default();
    if !selection.named() {
        return Ok(run);
    }
    let mut attempted = 0;
    while attempted < limit {
        let page = selection
            .page(
                access,
                run.refused.len() as u64,
                PAGE.min(limit - attempted),
            )
            .await?;
        if page.is_empty() {
            break;
        }
        for request_doc_id in page {
            attempted += 1;
            match stop_pending(access, &request_doc_id, selection.node_did).await {
                Ok(StopStep::Interrupt) => run.stopped += 1,
                Ok(StopStep::Leave) => {}
                Err(error) => run.refused.push(RefusedStop {
                    request_doc_id,
                    error,
                }),
            }
        }
    }
    run.more = !selection.page(access, 0, 1).await?.is_empty();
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
