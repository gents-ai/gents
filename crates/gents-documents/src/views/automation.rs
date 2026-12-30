use gents_protocol::document_query::{
    answer_for_question, fields, filed_under_sessions, Direction, Filter, Query, Selection,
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

#[derive(Debug, Clone)]
pub struct QuestionRows {
    node_did: String,
    doc_ids: Option<Vec<String>>,
    session_ids: Option<Vec<String>>,
    open_only: bool,
    for_reader: bool,
    limit: Option<u64>,
}

impl QuestionRows {
    pub fn new(node_did: impl Into<String>) -> Self {
        Self {
            node_did: node_did.into(),
            doc_ids: None,
            session_ids: None,
            open_only: false,
            for_reader: false,
            limit: None,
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

    pub fn open(mut self) -> Self {
        self.open_only = true;
        self
    }

    /// Only the questions put to the reader. A reader holding `bypass-dac`
    /// observes every question on the node, so document ACP no longer
    /// narrows a client's list to its own questions.
    pub fn for_reader(mut self) -> Self {
        self.for_reader = true;
        self
    }

    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

impl View for QuestionRows {
    type Collection = fields::question::Doc;
    type Row = gents_protocol::row::QuestionRow;

    fn query(&self, reader_did: &str) -> Query<Self::Collection> {
        use fields::question as f;
        let mut query = Query::select(Selection::all().field(f::DOC_ID))
            .filter(Filter::eq(f::NODE_DID, &self.node_did))
            .order_by(f::CREATED_AT, Direction::Desc);
        if let Some(ids) = &self.doc_ids {
            query = query.filter(Filter::any_of(f::DOC_ID, ids));
        }
        if let Some(ids) = &self.session_ids {
            query = query.filter(Filter::any_of(f::SESSION_ID, ids));
        }
        if self.open_only {
            query = query.filter(Filter::eq(f::STATUS, "open"));
        }
        if self.for_reader {
            query = query.filter(Filter::eq(f::ADDRESSEE_DID, reader_did));
        }
        if let Some(limit) = self.limit {
            query = query.limit(limit);
        }
        query
    }
}

/// The answers to questions the reader has already read or on one node: an
/// answer carries no node of its own, so it is narrowed by its ACP-governed
/// parent question.
#[derive(Debug, Clone)]
pub struct QuestionAnswerRows {
    node_did: Option<String>,
    for_reader: bool,
    question_doc_ids: Option<Vec<String>>,
    doc_ids: Option<Vec<String>>,
}

impl QuestionAnswerRows {
    pub fn for_questions(question_doc_ids: Vec<String>) -> Self {
        Self {
            node_did: None,
            for_reader: false,
            question_doc_ids: Some(question_doc_ids),
            doc_ids: None,
        }
    }

    pub fn for_node(node_did: impl Into<String>) -> Self {
        Self {
            node_did: Some(node_did.into()),
            for_reader: false,
            question_doc_ids: None,
            doc_ids: None,
        }
    }

    pub fn for_reader(mut self) -> Self {
        self.for_reader = true;
        self
    }

    pub fn doc_ids(mut self, doc_ids: Vec<String>) -> Self {
        self.doc_ids = Some(doc_ids);
        self
    }
}

impl View for QuestionAnswerRows {
    type Collection = fields::question_answer::Doc;
    type Row = gents_protocol::row::QuestionAnswerRow;

    /// An answer whose `question_doc_id` disagrees with its ACP parent
    /// `_questionID` belongs to neither.
    fn decode_rows(&self, rows: serde_json::Value) -> serde_json::Result<Vec<Self::Row>> {
        let mut decoded: Vec<Self::Row> = serde_json::from_value(rows)?;
        decoded.retain(|row| row.question_id.as_deref() == Some(row.question_doc_id.as_str()));
        Ok(decoded)
    }

    fn query(&self, reader_did: &str) -> Query<Self::Collection> {
        use fields::question_answer as f;
        let mut query = Query::select(Selection::all().field(f::DOC_ID))
            .order_by(f::CREATED_AT, Direction::Asc);
        if let Some(node_did) = &self.node_did {
            query = query.filter(answer_for_question(
                node_did,
                self.for_reader.then_some(reader_did),
            ));
        }
        if let Some(ids) = &self.question_doc_ids {
            query = query.filter(Filter::any_of(f::QUESTION_ID, ids));
        }
        if let Some(ids) = &self.doc_ids {
            query = query.filter(Filter::any_of(f::DOC_ID, ids));
        }
        query
    }
}
