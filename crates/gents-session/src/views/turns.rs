//! The turn budget a session's activity ran under, read back from the rows that
//! carry it: the request's claim-pinned allowance, the turn indices its provider
//! captures recorded, and the reason it ended.

use gents_protocol::document_query::{
    fields::{agent_request as request, rendered_request as capture},
    Direction, Filter, Query, Selection,
};
use gents_protocol::operations::session::SessionTurnReport;
use gents_protocol::request_admission::RequestPurpose;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::views::View;
use rapidhash::{HashMapExt, RapidHashMap};
use serde::Deserialize;

use super::{FiledSessions, RequestSessionRow};

/// The session key a report is filed under: a request row and a capture row
/// agree on it through the request's scope.
type Key = (String, String);

fn key(node_did: &str, session_id: &str) -> Key {
    (node_did.to_owned(), session_id.to_owned())
}

/// The public requests of each session in scope, which its latest one is
/// chosen from.
#[derive(Debug, Clone)]
pub struct SessionTurnRequests {
    pub sessions: FiledSessions,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionTurnRequestRow {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    #[serde(flatten)]
    pub session: RequestSessionRow,
    pub created_at: Option<String>,
    pub max_turns: Option<i64>,
    pub lifecycle_state: Option<RequestLifecycleState>,
    pub failure_reason: Option<String>,
    pub end_reason: Option<String>,
}

impl View for SessionTurnRequests {
    type Collection = request::Doc;
    type Row = SessionTurnRequestRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        Query::select(
            Selection::new()
                .field(request::DOC_ID)
                .field(request::FILED_UNDER_ID)
                .field(request::NODE_DID)
                .field(request::SESSION_ID)
                .field(request::REQUESTER_DID)
                .field(request::CREATED_AT)
                .field(request::MAX_TURNS)
                .field(request::LIFECYCLE_STATE)
                .field(request::FAILURE_REASON)
                .field(request::END_REASON),
        )
        .filter(Filter::eq(
            request::PURPOSE,
            RequestPurpose::PUBLIC.as_str(),
        ))
        .filter(Filter::any_of(
            request::SESSION_ID,
            self.sessions.session_ids(),
        ))
        .filter(Filter::any_of(
            request::FILED_UNDER_ID,
            self.sessions.documents(),
        ))
    }
}

/// Every capture of the requests in scope that belonged to the owned completion
/// loop, which is where the loop's own turn counter is recorded. Compaction and
/// auxiliary captures are excluded: their turns are not the request's.
#[derive(Debug, Clone)]
pub struct SessionTurnCaptures {
    /// Each request with the session document it is filed under.
    pub requests: RapidHashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionTurnCaptureRow {
    #[serde(rename = "_filed_underID")]
    pub filed_under: String,
    pub request_doc_id: String,
    pub turn_index: Option<i64>,
}

impl View for SessionTurnCaptures {
    type Collection = capture::Doc;
    type Row = SessionTurnCaptureRow;

    fn decode_rows(&self, rows: serde_json::Value) -> serde_json::Result<Vec<Self::Row>> {
        let mut rows: Vec<Self::Row> = serde_json::from_value(rows)?;
        rows.retain(|row| self.requests.get(&row.request_doc_id) == Some(&row.filed_under));
        Ok(rows)
    }

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        Query::select(
            Selection::new()
                .field(capture::FILED_UNDER_ID)
                .field(capture::REQUEST_DOC_ID)
                .field(capture::TURN_INDEX),
        )
        .filter(Filter::any_of(
            capture::REQUEST_DOC_ID,
            self.requests.keys().map(String::as_str),
        ))
        .filter(Filter::any_of(
            capture::FILED_UNDER_ID,
            self.requests.values().map(String::as_str),
        ))
        .filter(Filter::like(capture::CAPTURE_SCOPE, "inference.%"))
        .order_by(capture::TURN_INDEX, Direction::Desc)
    }
}

/// The reason a request ended, or none while it is still running. The ending the
/// terminal write recorded wins; otherwise a failure reason, or the terminal
/// lifecycle state, names it.
fn end_reason(row: &SessionTurnRequestRow) -> Option<String> {
    if let Some(reason) = row.end_reason.as_deref().map(str::trim) {
        if !reason.is_empty() {
            return Some(reason.to_owned());
        }
    }
    if let Some(reason) = row.failure_reason.as_deref().map(str::trim) {
        if !reason.is_empty() {
            return Some(reason.to_owned());
        }
    }
    let state = row.lifecycle_state?;
    state.is_terminal().then(|| state.as_str().to_owned())
}

/// Report each scoped session's latest request: the budget it was pinned to,
/// the turns its captures recorded, and why it ended.
pub async fn load_turn_reports(
    access: &dyn gents_store::config_client::ConfigRead,
    sessions: FiledSessions,
) -> Result<RapidHashMap<Key, SessionTurnReport>, gents_store::views::ViewError> {
    let mut reports = RapidHashMap::new();
    if sessions.is_empty() {
        return Ok(reports);
    }
    // The newest request per session. `created_at` is immutable per request, so
    // ordering by it and breaking its ties on the document id makes the choice
    // total: a repeated read cannot name a different request.
    let mut latest: RapidHashMap<Key, SessionTurnRequestRow> = RapidHashMap::new();
    for chunk in sessions.chunks(super::SESSION_SCOPE_QUERY_CHUNK_SIZE) {
        let rows =
            gents_store::views::read_view(access, &SessionTurnRequests { sessions: chunk }).await?;
        for row in rows {
            let Some(scope) = sessions.session_of(&row.session) else {
                continue;
            };
            let key = key(&scope.node_did, &scope.session_id);
            let order = |row: &SessionTurnRequestRow| (row.created_at.clone(), row.doc_id.clone());
            match latest.get(&key) {
                Some(current) if order(current) >= order(&row) => {}
                _ => {
                    latest.insert(key, row);
                }
            }
        }
    }
    if latest.is_empty() {
        return Ok(reports);
    }
    for (key, row) in &latest {
        reports.insert(
            key.clone(),
            SessionTurnReport {
                budget: row
                    .max_turns
                    .and_then(|turns| u64::try_from(turns).ok())
                    .filter(|turns| *turns > 0),
                used: None,
                end_reason: end_reason(row),
            },
        );
    }
    let requests = latest
        .values()
        .map(|row| (row.doc_id.clone(), row.session.filed_under.clone()))
        .collect();
    let captures = gents_store::views::read_view(access, &SessionTurnCaptures { requests }).await?;
    // A request's highest capture turn is the last turn it dispatched, and the
    // loop's counter starts at zero, so the turns used are one more than it.
    let mut highest: RapidHashMap<String, i64> = RapidHashMap::new();
    for row in captures {
        let Some(turn_index) = row.turn_index.filter(|turn| *turn >= 0) else {
            continue;
        };
        highest
            .entry(row.request_doc_id)
            .and_modify(|current| *current = (*current).max(turn_index))
            .or_insert(turn_index);
    }
    for (key, row) in &latest {
        let Some(report) = reports.get_mut(key) else {
            continue;
        };
        report.used = highest
            .get(&row.doc_id)
            .and_then(|turn| u64::try_from(*turn).ok())
            .map(|turn| turn + 1);
    }
    Ok(reports)
}

#[cfg(test)]
mod end_reason_tests {
    use super::*;

    fn row(
        end_reason: Option<&str>,
        failure_reason: Option<&str>,
        lifecycle_state: Option<RequestLifecycleState>,
    ) -> SessionTurnRequestRow {
        SessionTurnRequestRow {
            doc_id: "bae-request".into(),
            session: RequestSessionRow {
                filed_under: "session-doc".into(),
                node_did: Some("did:key:node".into()),
                session_id: Some("session".into()),
                requester_did: None,
            },
            created_at: None,
            max_turns: None,
            lifecycle_state,
            failure_reason: failure_reason.map(str::to_owned),
            end_reason: end_reason.map(str::to_owned),
        }
    }

    #[test]
    fn the_recorded_stop_wins_over_the_failure_reason_and_the_state() {
        assert_eq!(
            end_reason(&row(
                Some("turn_budget"),
                Some("provider failed"),
                Some(RequestLifecycleState::Failed)
            )),
            Some("turn_budget".to_owned())
        );
    }

    #[test]
    fn a_completed_run_without_a_stop_falls_back_to_its_state() {
        assert_eq!(
            end_reason(&row(None, None, Some(RequestLifecycleState::Completed))),
            Some("completed".to_owned())
        );
        assert_eq!(
            end_reason(&row(Some(""), None, Some(RequestLifecycleState::Completed))),
            Some("completed".to_owned())
        );
        assert_eq!(
            end_reason(&row(None, Some("provider failed"), None)),
            Some("provider failed".to_owned())
        );
    }
}
