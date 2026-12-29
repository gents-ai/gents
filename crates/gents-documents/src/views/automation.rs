use gents_protocol::document_query::{
    fields, filed_under_sessions, Direction, Filter, Query, Selection,
};
use gents_protocol::views::View;

#[derive(Debug, Clone)]
pub struct GoalRows {
    node_did: String,
    doc_ids: Option<Vec<String>>,
    session_ids: Option<Vec<String>>,
}

impl GoalRows {
    pub fn new(node_did: impl Into<String>) -> Self {
        Self {
            node_did: node_did.into(),
            doc_ids: None,
            session_ids: None,
        }
    }

    pub fn doc_ids(mut self, doc_ids: Vec<String>) -> Self {
        self.doc_ids = Some(doc_ids);
        self
    }

    pub fn sessions(mut self, session_ids: Vec<String>) -> Self {
        self.session_ids = Some(session_ids);
        self
    }
}

impl View for GoalRows {
    type Collection = fields::goal::Doc;
    type Row = gents_protocol::row::GoalRow;

    /// A Goal that names another session than the one it is filed under
    /// belongs to neither.
    fn decode_rows(&self, rows: serde_json::Value) -> serde_json::Result<Vec<Self::Row>> {
        let mut rows: Vec<serde_json::Value> = serde_json::from_value(rows)?;
        rows.retain(gents_protocol::session::filed_under_named_session);
        serde_json::from_value(rows.into())
    }

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        use fields::goal as f;
        let mut query = Query::select(
            Selection::new()
                .field(f::DOC_ID)
                .field(f::GOAL_ID)
                .field(f::SESSION_ID)
                .field(f::NODE_DID)
                .field(f::CREATION_KEY)
                .field(f::OBJECTIVE)
                .field(f::STATUS)
                .field(f::TOKEN_BUDGET)
                .field(f::TOKENS_USED)
                .field(f::TOKEN_USAGE_BASELINE)
                .field(f::ASSIGNMENT_ROOT_REQUEST_DOC_ID)
                .field(f::ACTIVE_TIME_SECONDS)
                .field(f::ACTIVE_STARTED_AT)
                .field(f::BLOCKED_REASON)
                .field(f::LAST_CONTINUED_FROM_REQUEST_ID)
                .field(f::CONTINUATION_SEQUENCE)
                .field(f::WRAPUP_REQUESTED)
                .field(f::WRAPUP_COMPLETED)
                .field(f::INFRASTRUCTURE_RETRY_COUNT)
                .field(f::MAX_INFRASTRUCTURE_RETRIES)
                .field(f::LAST_FAILURE)
                .field(f::COMPLETION_EVIDENCE)
                .field(f::AUTO_RESUME_AT_RESET)
                .field(f::CREATED_AT)
                .field(f::UPDATED_AT)
                .filed_session(),
        )
        .filter(Filter::eq(f::NODE_DID, &self.node_did))
        .order_by(f::GOAL_ID, Direction::Asc);
        if let Some(ids) = &self.doc_ids {
            query = query.filter(Filter::any_of(f::DOC_ID, ids));
        }
        if let Some(ids) = &self.session_ids {
            query = query
                .filter(Filter::any_of(f::SESSION_ID, ids))
                .filter(filed_under_sessions(&self.node_did, ids));
        }
        query
    }
}
