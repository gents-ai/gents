pub mod bindings;
pub mod context_calls;
mod observation;
pub mod reductions;
pub mod requests;
pub mod steers;
pub mod transcript;
pub mod turns;

use gents_protocol::document_query::{
    fields::agent_session as session, Direction, Filter, Query, Selection,
};
use gents_protocol::operations::session::SessionListInput;
use gents_protocol::session::{decode_session_row, AgentSession, SessionScope};
use gents_protocol::views::View;
use rapidhash::RapidHashMap;
use serde::{Deserialize, Deserializer, Serialize};

/// Caps session-scope view query batches so large session listings stay well
/// within DefraDB's query-planner limits.
pub(crate) const SESSION_SCOPE_QUERY_CHUNK_SIZE: usize = 20;

#[derive(Debug, Clone, Serialize)]
pub struct SessionRow {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    #[serde(flatten)]
    pub session: AgentSession,
}

impl<'de> Deserialize<'de> for SessionRow {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let row = decode_session_row(&value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            doc_id: row.doc_id,
            session: row.session,
        })
    }
}

fn selection() -> Selection<session::Doc> {
    Selection::new()
        .field(session::DOC_ID)
        .field(session::SESSION_ID)
        .field(session::NODE_DID)
        .field(session::REQUESTER_DID)
        .field(session::AGENT_DID)
        .field(session::CREATED_AT)
        .field(session::CLOSED_AT)
        .field(session::STOPPED_AT)
        .field(session::ARCHIVED_AT)
        .field(session::ARCHIVE_REVISION)
        .field(session::TITLE)
        .field(session::PROVENANCE)
        .field(session::OBSERVATION)
        .field(session::TAGS)
}

fn scoped(input: &SessionListInput, reader_did: &str) -> Query<session::Doc> {
    let mut query = Query::select(selection());
    if let Some(node) = &input.node_did {
        query = query.filter(Filter::eq(session::NODE_DID, node));
    } else {
        query = query.filter(Filter::eq(session::REQUESTER_DID, reader_did));
    }
    if let Some(requester) = &input.requester_did {
        query = query.filter(Filter::eq(session::REQUESTER_DID, requester));
    }
    if let Some(id) = &input.session_id {
        query = query.filter(Filter::eq(session::SESSION_ID, id));
    }
    if !input.include_archived {
        query = query.filter(Filter::is_null(session::ARCHIVED_AT));
    }
    if let Some(since) = &input.since {
        query = query.filter(Filter::gt(session::CREATED_AT, since));
    }
    query
}

#[derive(Debug, Clone, Default)]
pub struct SessionList {
    pub input: SessionListInput,
}

impl View for SessionList {
    type Collection = session::Doc;
    type Row = SessionRow;

    fn query(&self, reader_did: &str) -> Query<Self::Collection> {
        SessionPage {
            input: self.input.clone(),
            limit: self.input.limit.map(u64::from),
            ..Default::default()
        }
        .query(reader_did)
    }
}

#[derive(Debug, Clone)]
pub struct SessionPosition {
    pub created_at: String,
    pub session_id: String,
    pub node_did: Option<String>,
    pub inclusive: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum SessionState {
    Open,
    Closed,
}

#[derive(Debug, Clone, Default)]
pub struct SessionPage {
    pub input: SessionListInput,
    pub agent_did: Option<String>,
    pub exclude_session_id: Option<String>,
    pub doc_id: Option<String>,
    pub doc_ids: Option<Vec<String>>,
    pub state: Option<SessionState>,
    pub tag: Option<String>,
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    pub after: Option<SessionPosition>,
    pub limit: Option<u64>,
}

impl View for SessionPage {
    type Collection = session::Doc;
    type Row = SessionRow;

    fn query(&self, reader_did: &str) -> Query<Self::Collection> {
        let mut query = ordered(scoped(&self.input, reader_did));
        if let Some(agent) = &self.agent_did {
            query = query.filter(Filter::eq(session::AGENT_DID, agent));
        }
        if let Some(id) = &self.exclude_session_id {
            query = query.filter(Filter::ne(session::SESSION_ID, id));
        }
        if let Some(id) = &self.doc_id {
            query = query.filter(Filter::eq(session::DOC_ID, id));
        }
        if let Some(ids) = &self.doc_ids {
            query = query.filter(Filter::any_of(session::DOC_ID, ids));
        }
        if let Some(state) = self.state {
            query = query.filter(match state {
                SessionState::Open => Filter::is_null(session::CLOSED_AT),
                SessionState::Closed => Filter::not_null(session::CLOSED_AT),
            });
        }
        if let Some(tag) = &self.tag {
            query = query.filter(Filter::contains(session::TAGS, tag));
        }
        if let Some(time) = &self.created_after {
            query = query.filter(Filter::ge(session::CREATED_AT, time));
        }
        if let Some(time) = &self.created_before {
            query = query.filter(Filter::lt(session::CREATED_AT, time));
        }
        if let Some(after) = &self.after {
            let id = if after.inclusive {
                Filter::le(session::SESSION_ID, &after.session_id)
            } else {
                Filter::lt(session::SESSION_ID, &after.session_id)
            };
            let mut branches = vec![
                Filter::lt(session::CREATED_AT, &after.created_at),
                Filter::eq(session::CREATED_AT, &after.created_at).and(id),
            ];
            if let Some(node) = &after.node_did {
                branches.push(
                    Filter::eq(session::CREATED_AT, &after.created_at)
                        .and(Filter::eq(session::SESSION_ID, &after.session_id))
                        .and(Filter::lt(session::NODE_DID, node)),
                );
            }
            query = query.filter(Filter::any(branches));
        }
        if let Some(limit) = self.limit {
            query = query.limit(limit);
        }
        query
    }
}

/// The sessions a view reads the rows of: the documents the rows are filed
/// under, and the IDs they carry, which their index is ordered by.
#[derive(Debug, Clone, Default)]
pub struct FiledSessions {
    scopes: RapidHashMap<String, SessionScope>,
}

impl FiledSessions {
    pub fn of<'a>(sessions: impl IntoIterator<Item = &'a SessionRow>) -> Self {
        Self {
            scopes: sessions
                .into_iter()
                .map(|row| (row.doc_id.clone(), SessionScope::from(&row.session)))
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.scopes.is_empty()
    }

    pub(crate) fn chunks(&self, chunk_size: usize) -> Vec<Self> {
        let mut entries: Vec<(&String, &SessionScope)> = self.scopes.iter().collect();
        entries.sort_by_key(|(left, _)| *left);
        entries
            .chunks(chunk_size.max(1))
            .map(|chunk| Self {
                scopes: chunk
                    .iter()
                    .map(|(doc_id, scope)| ((*doc_id).clone(), (*scope).clone()))
                    .collect(),
            })
            .collect()
    }

    fn documents(&self) -> impl Iterator<Item = &str> {
        self.scopes.keys().map(String::as_str)
    }

    fn session_ids(&self) -> impl Iterator<Item = &str> {
        self.scopes.values().map(|scope| scope.session_id.as_str())
    }

    /// The session `row` belongs to: the one it is filed under, when it names
    /// that session as its own.
    pub fn session_of(&self, row: &RequestSessionRow) -> Option<&SessionScope> {
        self.scopes.get(&row.filed_under).filter(|scope| {
            row.node_did.as_ref() == Some(&scope.node_did)
                && row.session_id.as_ref() == Some(&scope.session_id)
                && row.requester_did == scope.requester_did
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RequestSessionRow {
    #[serde(rename = "_filed_underID")]
    pub filed_under: String,
    pub node_did: Option<String>,
    pub session_id: Option<String>,
    pub requester_did: Option<String>,
}

/// The session of each public request of `sessions`.
#[derive(Debug, Clone)]
pub struct SessionRequestScopes {
    pub sessions: FiledSessions,
}

impl View for SessionRequestScopes {
    type Collection = gents_protocol::document_query::fields::agent_request::Doc;
    type Row = RequestSessionRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        use gents_protocol::document_query::fields::agent_request as request;
        Query::select(
            Selection::new()
                .field(request::FILED_UNDER_ID)
                .field(request::NODE_DID)
                .field(request::SESSION_ID)
                .field(request::REQUESTER_DID),
        )
        .filter(Filter::eq(
            request::PURPOSE,
            gents_protocol::request_admission::RequestPurpose::PUBLIC.as_str(),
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

pub async fn load_request_scopes(
    access: &dyn gents_store::config_client::ConfigRead,
    sessions: &FiledSessions,
) -> Result<Vec<RequestSessionRow>, gents_store::views::ViewError> {
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for chunk in sessions.chunks(SESSION_SCOPE_QUERY_CHUNK_SIZE) {
        let batch =
            gents_store::views::read_view(access, &SessionRequestScopes { sessions: chunk })
                .await?;
        rows.extend(batch);
    }
    Ok(rows)
}

#[derive(Debug, Clone, Default)]
pub struct SessionCount {
    pub page: SessionPage,
}

impl View for SessionCount {
    type Collection = session::Doc;
    type Row = u64;

    fn query(&self, reader_did: &str) -> Query<Self::Collection> {
        self.page.query(reader_did).counted()
    }
}

fn ordered(query: Query<session::Doc>) -> Query<session::Doc> {
    query
        .order_by(session::CREATED_AT, Direction::Desc)
        .order_by(session::SESSION_ID, Direction::Desc)
        .order_by(session::NODE_DID, Direction::Desc)
        .order_by(session::REQUESTER_DID, Direction::Desc)
        .order_by(session::DOC_ID, Direction::Desc)
}

#[derive(Debug, Clone)]
pub struct ScopedSessions {
    pub scopes: Vec<gents_protocol::session::SessionScope>,
    pub include_archived: bool,
}

impl View for ScopedSessions {
    type Collection = session::Doc;
    type Row = SessionRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        let mut query =
            Query::select(selection()).filter(Filter::any(self.scopes.iter().map(|scope| {
                gents_protocol::document_query::session_scope(
                    &scope.node_did,
                    &scope.session_id,
                    scope.requester_did.as_deref(),
                )
            })));
        if !self.include_archived {
            query = query.filter(Filter::is_null(session::ARCHIVED_AT));
        }
        ordered(query)
    }
}

#[cfg(all(test, feature = "embedded-node"))]
mod scope_chunking_tests {
    use super::*;
    use serde_json::json;

    #[nuclei::test]
    async fn load_request_scopes_and_turn_reports_chunk_more_than_fifty_scopes() {
        let db = gents_store::test_support::TestStore::start(
            "chunked-session-scopes",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let access = gents_store::config_client::ConfigAccess::local_as(
            db.node.clone(),
            db.node_identity.did().parse().unwrap(),
        );
        let node_did = db.node_identity.did().to_owned();
        let agent_input = gents_protocol::graphql::graphql_input_literal(&json!({
            "node_did": node_did,
            "agent_did": "default",
            "display_name": "default",
        }))
        .unwrap();
        let agent_created = access
            .write(
                "views.scope_chunking.seed_agent",
                &format!("mutation {{ create_Agent(input: {agent_input}) {{ _docID }} }}"),
            )
            .await
            .unwrap();
        let agent_doc_id = gents_store::graphql::created_doc_id(&agent_created, "Agent").unwrap();
        let total_sessions = 60usize;
        for index in 0..total_sessions {
            let session_id = format!("session-{index:03}");
            let session_input = gents_protocol::graphql::graphql_input_literal(&json!({
                "_agentID": agent_doc_id,
                "node_did": node_did,
                "session_id": session_id,
                "agent_did": "default",
                "created_at": format!("2026-01-01T00:00:{index:02}Z"),
            }))
            .unwrap();
            let created = access
                .write(
                    "views.scope_chunking.seed_session",
                    &format!(
                        "mutation {{ create_AgentSession(input: {session_input}) {{ _docID }} }}"
                    ),
                )
                .await
                .unwrap();
            let session_doc_id =
                gents_store::graphql::created_doc_id(&created, "AgentSession").unwrap();
            if matches!(index, 0 | 19 | 20 | 39 | 40 | 59) {
                let input = gents_protocol::graphql::graphql_input_literal(&json!({
                    "_filed_underID": session_doc_id,
                    "purpose": "normal",
                    "request_id": format!("req-{index:03}"),
                    "node_did": node_did,
                    "session_id": session_id,
                    "created_at": format!("2026-01-01T00:00:{index:02}Z"),
                    "lifecycle_state": "completed",
                    "max_turns": 12,
                    "agent_did": "default",
                    "backend_id": "backend",
                    "content": "hello",
                }))
                .unwrap();
                access
                    .write(
                        "views.scope_chunking.seed",
                        &format!("mutation {{ create_AgentRequest(input: {input}) {{ _docID }} }}"),
                    )
                    .await
                    .unwrap();
            }
        }

        let session_rows = access
            .read_view(&SessionPage {
                input: SessionListInput {
                    node_did: Some(node_did.clone()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(session_rows.len(), total_sessions);
        let mut with_duplicates = session_rows.clone();
        with_duplicates.push(session_rows[0].clone());
        with_duplicates.push(session_rows[59].clone());
        let filed = FiledSessions::of(&with_duplicates);

        let request_rows = load_request_scopes(&access, &filed)
            .await
            .expect("chunked request scopes query should succeed for 60+ scopes");
        assert_eq!(request_rows.len(), 6);

        let reports = turns::load_turn_reports(&access, filed)
            .await
            .expect("chunked turn reports query should succeed for 60+ scopes");
        assert_eq!(reports.len(), 6);
        for index in [0usize, 19, 20, 39, 40, 59] {
            let key = (node_did.clone(), format!("session-{index:03}"));
            let report = reports
                .get(&key)
                .unwrap_or_else(|| panic!("missing turn report for {key:?}"));
            assert_eq!(report.budget, Some(12));
            assert_eq!(report.end_reason.as_deref(), Some("completed"));
        }

        db.node.shutdown().await.unwrap();
    }
}
