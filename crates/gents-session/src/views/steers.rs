use gents_protocol::document_query::{
    fields::agent_message as message, filed_under_session, Filter, Query, Selection,
};
use gents_protocol::operations::session::{SteerReceipt, SteerStatus};
use gents_protocol::output::rows::provider_turn_index;
use gents_protocol::request_input::QueueDelivery;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_protocol::session::SessionScope;
use gents_protocol::views::View;
use serde::{Deserialize, Serialize};

use super::requests::{RequestOrder, RequestRows};
use super::transcript::Scope;
use crate::request::lifecycle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum SteerEnding {
    Folded,
    Replaced,
    Removed,
    Other,
}

fn is_steer(row: &AgentRequestRow) -> bool {
    row.input
        .as_ref()
        .and_then(|input| input.queue.as_ref())
        .is_some_and(|queue| queue.delivery == QueueDelivery::Steer)
}

#[derive(Debug, Clone)]
pub struct SteerHeadMessages {
    pub scope: SessionScope,
    pub request_doc_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SteerHeadMessageRow {
    #[serde(default)]
    pub request_doc_id: Option<String>,
    #[serde(default)]
    pub message_key: Option<String>,
    #[serde(default)]
    pub sequence: Option<i64>,
}

impl View for SteerHeadMessages {
    type Collection = message::Doc;
    type Row = SteerHeadMessageRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        Query::select(
            Selection::new()
                .field(message::REQUEST_DOC_ID)
                .field(message::MESSAGE_KEY)
                .field(message::SEQUENCE),
        )
        .filter(filed_under_session(
            &self.scope.node_did,
            &self.scope.session_id,
        ))
        .filter(Filter::any_of(
            message::REQUEST_DOC_ID,
            &self.request_doc_ids,
        ))
    }
}

fn ending(row: &AgentRequestRow) -> SteerEnding {
    if lifecycle::folded_into(row).is_some() {
        SteerEnding::Folded
    } else if lifecycle::replaced_by(row).is_some() {
        SteerEnding::Replaced
    } else if lifecycle::removed_by_author(row) {
        SteerEnding::Removed
    } else {
        SteerEnding::Other
    }
}

fn steer_status(state: RequestLifecycleState, ending: SteerEnding) -> SteerStatus {
    use RequestLifecycleState as State;
    match (state, ending) {
        (State::Pending | State::WorkspaceBindingPending, _) => SteerStatus::Pending,
        (State::Superseded, SteerEnding::Folded) => SteerStatus::Folded,
        (State::Superseded, SteerEnding::Replaced) => SteerStatus::Replaced,
        (State::Superseded, _) => SteerStatus::Removed,
        (State::Interrupted, SteerEnding::Removed) => SteerStatus::Removed,
        (State::Interrupted, _) => SteerStatus::Ran,
        (State::Dead, _) => SteerStatus::Expired,
        _ => SteerStatus::Ran,
    }
}

fn read_by_turn(row: &AgentRequestRow, messages: &[SteerHeadMessageRow]) -> Option<u64> {
    let head = row.superseded_by_request_doc_id.as_deref()?.trim();
    if head.is_empty() {
        return None;
    }
    let folded_key = lifecycle::folded_message_key(head, row.doc_id.as_deref()?);
    let folded_sequence = messages
        .iter()
        .find(|message| {
            message.request_doc_id.as_deref() == Some(head)
                && message.message_key.as_deref() == Some(folded_key.as_str())
        })?
        .sequence?;
    let earlier = messages
        .iter()
        .filter(|message| {
            message.request_doc_id.as_deref() == Some(head)
                && message
                    .sequence
                    .is_some_and(|sequence| sequence < folded_sequence)
        })
        .filter_map(|message| provider_turn_index(message.message_key.as_deref()?, head))
        .max();
    Some(earlier.map_or(1, |turn| u64::from(turn) + 2))
}

fn receipt(row: &AgentRequestRow, messages: &[SteerHeadMessageRow]) -> SteerReceipt {
    let state = row
        .lifecycle_state
        .unwrap_or(RequestLifecycleState::Pending);
    let status = steer_status(state, ending(row));
    let settled_at = match status {
        SteerStatus::Folded
        | SteerStatus::Replaced
        | SteerStatus::Removed
        | SteerStatus::Expired => row.terminalized_at.clone(),
        SteerStatus::Pending | SteerStatus::Ran => None,
    };
    let by_request = match status {
        SteerStatus::Folded | SteerStatus::Replaced => row.superseded_by_request.clone(),
        _ => None,
    };
    let read_by_turn = match status {
        SteerStatus::Folded => read_by_turn(row, messages),
        _ => None,
    };
    let reason = match status {
        SteerStatus::Expired => row.failure_reason.clone(),
        _ => None,
    };
    SteerReceipt {
        request_id: row.request_id.clone(),
        status,
        created_at: row.created_at.clone(),
        settled_at,
        by_request,
        read_by_turn,
        reason,
    }
}

/// What became of each steer sent to a session, oldest first.
pub async fn load_steer_receipts(
    access: &dyn gents_store::config_client::ConfigRead,
    scope: &SessionScope,
) -> Result<Vec<SteerReceipt>, gents_store::views::ViewError> {
    let mut rows = gents_store::views::read_view(
        access,
        &RequestRows::new(Scope::Session(scope.clone()))
            .public()
            .order(RequestOrder::Oldest)
            .show_unreadable(),
    )
    .await?;
    rows.retain(is_steer);
    let mut folded_heads: Vec<String> = rows
        .iter()
        .filter(|row| lifecycle::folded_into(row).is_some())
        .filter_map(|row| row.superseded_by_request_doc_id.as_deref())
        .map(str::trim)
        .filter(|doc_id| !doc_id.is_empty())
        .map(str::to_owned)
        .collect();
    folded_heads.sort();
    folded_heads.dedup();
    let messages = if folded_heads.is_empty() {
        Vec::new()
    } else {
        gents_store::views::read_view(
            access,
            &SteerHeadMessages {
                scope: scope.clone(),
                request_doc_ids: folded_heads,
            },
        )
        .await?
    };
    Ok(rows.iter().map(|row| receipt(row, &messages)).collect())
}

#[cfg(test)]
mod tests {
    use super::{steer_status, SteerEnding};
    use gents_protocol::operations::session::SteerStatus;
    use gents_protocol::request_lifecycle::RequestLifecycleState;

    #[test]
    fn steer_status_matches_lean() {
        gents_lean_vocab::families::contracts_steer_status::replay::<
            RequestLifecycleState,
            SteerEnding,
            SteerStatus,
        >(|input| steer_status(input.state, input.ending));
    }
}
