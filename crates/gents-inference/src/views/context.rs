use gents_protocol::document_query::{
    fields::inference_call, kind, Direction, Field, Filter, Query, Selection,
};
use gents_protocol::views::View;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ContextCallRow {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub request_doc_id: Option<String>,
    pub request_id: Option<String>,
    pub call_id: Option<String>,
    pub call_seq: Option<i64>,
    pub queued_at: Option<String>,
    pub context_accounting_json: Option<String>,
}

pub fn retain_latest(rows: &mut Vec<ContextCallRow>, limit: usize) {
    rows.sort_by(|left, right| {
        right
            .queued_at
            .cmp(&left.queued_at)
            .then_with(|| right.call_seq.cmp(&left.call_seq))
            .then_with(|| right.call_id.cmp(&left.call_id))
            .then_with(|| right.doc_id.cmp(&left.doc_id))
    });
    rows.truncate(limit);
}

/// The position after the rows read so far, in view order. `_docID` has no
/// range operators, so the rows already read that share the last row's
/// queued time, sequence and call ID are left out by identity in `seen`.
#[derive(Debug, Clone)]
pub struct ContextCursor {
    pub queued_at: Option<String>,
    pub call_seq: Option<i64>,
    pub call_id: Option<String>,
    pub seen: Vec<String>,
}

impl ContextCursor {
    /// The position after `page`, read after `previous` (`None` before the
    /// first page). An empty page leaves the position where it was.
    pub fn after_page(previous: Option<Self>, page: &[ContextCallRow]) -> Option<Self> {
        let Some(last) = page.last() else {
            return previous;
        };
        let tied = |queued_at: &Option<String>,
                    call_seq: &Option<i64>,
                    call_id: &Option<String>| {
            *queued_at == last.queued_at && *call_seq == last.call_seq && *call_id == last.call_id
        };
        let mut seen = previous
            .filter(|cursor| tied(&cursor.queued_at, &cursor.call_seq, &cursor.call_id))
            .map(|cursor| cursor.seen)
            .unwrap_or_default();
        seen.extend(
            page.iter()
                .rev()
                .take_while(|row| tied(&row.queued_at, &row.call_seq, &row.call_id))
                .map(|row| row.doc_id.clone()),
        );
        Some(Self {
            queued_at: last.queued_at.clone(),
            call_seq: last.call_seq,
            call_id: last.call_id.clone(),
            seen,
        })
    }
}

enum Scope {
    Indexed(String),
    Retained {
        session_id: String,
        empty: bool,
        queued_at_least: Option<String>,
    },
}

pub struct ContextCalls {
    node_did: String,
    scope: Scope,
    requests: Option<Vec<String>>,
    after: Option<ContextCursor>,
    limit: Option<u64>,
}

impl ContextCalls {
    pub fn indexed(node_did: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self::new(node_did, Scope::Indexed(session_id.into()))
    }

    pub fn retained_null(
        node_did: impl Into<String>,
        session_id: impl Into<String>,
        queued_at_least: Option<String>,
    ) -> Self {
        Self::new(
            node_did,
            Scope::Retained {
                session_id: session_id.into(),
                empty: false,
                queued_at_least,
            },
        )
    }

    pub fn retained_empty(
        node_did: impl Into<String>,
        session_id: impl Into<String>,
        queued_at_least: Option<String>,
    ) -> Self {
        Self::new(
            node_did,
            Scope::Retained {
                session_id: session_id.into(),
                empty: true,
                queued_at_least,
            },
        )
    }

    fn new(node_did: impl Into<String>, scope: Scope) -> Self {
        Self {
            node_did: node_did.into(),
            scope,
            requests: None,
            after: None,
            limit: None,
        }
    }

    pub fn for_requests(mut self, requests: Vec<String>) -> Self {
        self.requests = Some(requests);
        self
    }

    pub fn after(mut self, cursor: ContextCursor) -> Self {
        self.after = Some(cursor);
        self
    }

    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

impl View for ContextCalls {
    type Collection = inference_call::Doc;
    type Row = ContextCallRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        let mut query = Query::select(
            Selection::new()
                .field(inference_call::DOC_ID)
                .field(inference_call::REQUEST_DOC_ID)
                .field(inference_call::REQUEST_ID)
                .field(inference_call::CALL_ID)
                .field(inference_call::CALL_SEQ)
                .field(inference_call::QUEUED_AT)
                .field(inference_call::CONTEXT_ACCOUNTING_JSON),
        )
        .filter(Filter::eq(inference_call::NODE_DID, &self.node_did))
        .filter(Filter::eq(inference_call::CALL_KIND, "inference"))
        // A session whose calls account nothing, as an import's do, is otherwise paged through
        // to its end on every read.
        .filter(Filter::not_null(inference_call::CONTEXT_ACCOUNTING_JSON))
        .order_by(inference_call::QUEUED_AT, Direction::Desc)
        .order_by(inference_call::CALL_SEQ, Direction::Desc)
        .order_by(inference_call::CALL_ID, Direction::Desc)
        .order_by(inference_call::DOC_ID, Direction::Desc);
        let (session_id, named) = match &self.scope {
            Scope::Indexed(session_id) => (session_id, Some(session_id.as_str())),
            Scope::Retained {
                session_id, empty, ..
            } => (session_id, empty.then_some("")),
        };
        query = query
            .filter(gents_protocol::document_query::filed_under_session(
                &self.node_did,
                session_id,
            ))
            .filter(text_equal(inference_call::SESSION_ID, named));
        if let Scope::Retained {
            queued_at_least: Some(lower_bound),
            ..
        } = &self.scope
        {
            query = query.filter(Filter::ge(inference_call::QUEUED_AT, lower_bound));
        }
        if let Some(requests) = &self.requests {
            query = query.filter(Filter::any_of(inference_call::REQUEST_DOC_ID, requests));
        }
        if let Some(cursor) = &self.after {
            query = query.filter(descending_cursor(cursor));
        }
        if let Some(limit) = self.limit {
            query = query.limit(limit);
        }
        query
    }
}

fn text_equal(
    field: Field<inference_call::Doc, kind::Str>,
    value: Option<&str>,
) -> Filter<inference_call::Doc> {
    match value {
        Some(value) => Filter::eq(field, value),
        None => Filter::is_null(field),
    }
}

fn descending_cursor(cursor: &ContextCursor) -> Filter<inference_call::Doc> {
    let queued_equal = text_equal(inference_call::QUEUED_AT, cursor.queued_at.as_deref());
    let sequence_equal = match cursor.call_seq {
        Some(value) => Filter::eq(inference_call::CALL_SEQ, value),
        None => Filter::is_null(inference_call::CALL_SEQ),
    };
    let call_equal = text_equal(inference_call::CALL_ID, cursor.call_id.as_deref());
    let mut branches = Vec::new();
    if let Some(value) = &cursor.queued_at {
        branches.push(Filter::any([
            Filter::lt(inference_call::QUEUED_AT, value),
            Filter::is_null(inference_call::QUEUED_AT),
        ]));
    }
    if let Some(value) = cursor.call_seq {
        branches.push(queued_equal.clone().and(Filter::any([
            Filter::lt(inference_call::CALL_SEQ, value),
            Filter::is_null(inference_call::CALL_SEQ),
        ])));
    }
    if let Some(value) = &cursor.call_id {
        branches.push(Filter::all([
            queued_equal.clone(),
            sequence_equal.clone(),
            Filter::any([
                Filter::lt(inference_call::CALL_ID, value),
                Filter::is_null(inference_call::CALL_ID),
            ]),
        ]));
    }
    branches.push(Filter::all([
        queued_equal,
        sequence_equal,
        call_equal,
        Filter::none_of(inference_call::DOC_ID, &cursor.seen),
    ]));
    Filter::any(branches)
}
