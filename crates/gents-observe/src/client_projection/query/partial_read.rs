use std::collections::{BTreeMap, BTreeSet};

use super::collection_roots::{decode_view_root, replace_collection_roots, root, Root};
use super::snapshot_loaders::{complete_access_snapshot_requests, selected_node_root};
use super::*;
use crate::client_projection::store::request_in_scope;
use gents_documents::views::automation::GoalRows;
use gents_documents::views::config::NodeList;
use gents_protocol::document_query::QuerySet;
use gents_protocol::operations::session::SessionListInput;
use gents_protocol::row::GoalRow;
use gents_protocol::session::SessionScope;
use gents_protocol::views::View;
use gents_session::views::requests::RequestRows;
use gents_session::views::transcript::Scope;
use gents_session::views::{SessionList, SessionRow};
use gents_store::config_client::ConfigAccess;
use gents_store::views::{ViewError, ViewSet};

const DOC_BATCH_SIZE: usize = 128;

/// What one partial read of a node reads (`ObserverResync.startCollections`):
/// the self-contained roots, the session scopes, the trigger-caused request
/// documents, and the scoped goal documents/sessions queued since the last read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartialRead {
    pub roots: BTreeSet<CollectionRoot>,
    /// Session scopes whose session row and requests are read again
    /// (`ObserverResync.Delivery.reloadSessionScope`).
    pub scopes: BTreeSet<SessionScope>,
    /// Specific request documents (trigger-caused `AgentRequest` updates)
    /// patched in place (`ObserverResync.Delivery.reloadRequestDocs`).
    pub request_docs: BTreeMap<String, SessionScope>,
    /// Specific goal documents (non-deleted scoped `Goal` updates) patched in
    /// place (`ObserverResync.Delivery.reloadRequestDocs`).
    pub goal_docs: BTreeMap<String, String>,
    /// Session IDs whose goals were deleted and should be reloaded for that
    /// session only (`ObserverResync.Delivery.reloadRequestDocs`).
    pub goal_sessions: BTreeSet<String>,
}

impl PartialRead {
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
            && self.scopes.is_empty()
            && self.request_docs.is_empty()
            && self.goal_docs.is_empty()
            && self.goal_sessions.is_empty()
    }

    pub fn extend(&mut self, other: Self) {
        self.roots.extend(other.roots);
        self.scopes.extend(other.scopes);
        self.request_docs.extend(other.request_docs);
        self.goal_docs.extend(other.goal_docs);
        self.goal_sessions.extend(other.goal_sessions);
    }

    pub(crate) fn has_scoped_patches(&self) -> bool {
        !self.scopes.is_empty()
            || !self.request_docs.is_empty()
            || !self.goal_docs.is_empty()
            || !self.goal_sessions.is_empty()
    }

    pub(crate) fn named_session_ids(&self) -> Vec<String> {
        let mut sessions = BTreeSet::new();
        for scope in &self.scopes {
            sessions.insert(scope.session_id.as_str());
        }
        for scope in self.request_docs.values() {
            sessions.insert(scope.session_id.as_str());
        }
        for session_id in self.goal_docs.values() {
            sessions.insert(session_id.as_str());
        }
        for session_id in &self.goal_sessions {
            sessions.insert(session_id.as_str());
        }
        sessions.into_iter().map(str::to_owned).collect()
    }
}

struct PartialReadBatch {
    node_did: String,
    roots: Vec<CollectionRoot>,
    scopes: Vec<(SessionScope, SessionList, RequestRows)>,
    request_doc_views: Vec<RequestRows>,
    goal_doc_views: Vec<GoalRows>,
    goal_session_views: Vec<GoalRows>,
}

struct PartialReadDecoded {
    nodes: Vec<<NodeList as View>::Row>,
    sessions: Vec<(SessionScope, Vec<SessionRow>)>,
    scope_seeds: Vec<AgentRequestRow>,
    request_doc_rows: Vec<AgentRequestRow>,
    goals: Vec<GoalRow>,
    response: serde_json::Value,
    root_start_index: usize,
}

impl PartialReadBatch {
    fn new(node_did: &str, read: &PartialRead) -> Self {
        let roots = read
            .roots
            .iter()
            .copied()
            .filter(|root| *root != CollectionRoot::Nodes)
            .collect();
        let scopes = read
            .scopes
            .iter()
            .map(|scope| {
                (
                    scope.clone(),
                    SessionList {
                        input: SessionListInput {
                            node_did: Some(scope.node_did.clone()),
                            session_id: Some(scope.session_id.clone()),
                            requester_did: scope.requester_did.clone(),
                            include_archived: true,
                            since: None,
                            limit: None,
                        },
                    },
                    RequestRows::new(Scope::Session(scope.clone()))
                        .nonterminal()
                        .show_unreadable(),
                )
            })
            .collect();
        let request_doc_ids = read.request_docs.keys().cloned().collect::<Vec<_>>();
        let request_doc_views = request_doc_ids
            .chunks(DOC_BATCH_SIZE)
            .filter(|batch| !batch.is_empty())
            .map(|batch| {
                RequestRows::new(Scope::Node(node_did.to_owned()))
                    .public()
                    .doc_ids(batch.to_vec())
                    .show_unreadable()
            })
            .collect();
        let skip_goal_patches = read.roots.contains(&CollectionRoot::Goals);
        let goal_doc_views = if skip_goal_patches {
            Vec::new()
        } else {
            let ids = read.goal_docs.keys().cloned().collect::<Vec<_>>();
            ids.chunks(DOC_BATCH_SIZE)
                .filter(|batch| !batch.is_empty())
                .map(|batch| GoalRows::new(node_did).doc_ids(batch.to_vec()))
                .collect()
        };
        let goal_session_views = if skip_goal_patches {
            Vec::new()
        } else {
            let sessions = read.goal_sessions.iter().cloned().collect::<Vec<_>>();
            sessions
                .chunks(DOC_BATCH_SIZE)
                .filter(|batch| !batch.is_empty())
                .map(|batch| GoalRows::new(node_did).sessions(batch.to_vec()))
                .collect()
        };
        Self {
            node_did: node_did.to_owned(),
            roots,
            scopes,
            request_doc_views,
            goal_doc_views,
            goal_session_views,
        }
    }
}

impl ViewSet for PartialReadBatch {
    type Rows = PartialReadDecoded;

    fn render(&self, reader_did: &str) -> gents_protocol::document_query::Rendered {
        let mut queries = QuerySet::new().root(
            "node_root",
            &<root::Nodes as Root>::view(&self.node_did).query(reader_did),
        );
        let mut index = 0usize;
        for root in &self.roots {
            queries = root.add_to_query_set(queries, index, &self.node_did, reader_did);
            index += 1;
        }
        for (_, session_view, seed_view) in &self.scopes {
            queries = queries.indexed(index, &session_view.query(reader_did));
            index += 1;
            queries = queries.indexed(index, &seed_view.query(reader_did));
            index += 1;
        }
        for view in &self.request_doc_views {
            queries = queries.indexed(index, &view.query(reader_did));
            index += 1;
        }
        for view in &self.goal_doc_views {
            queries = queries.indexed(index, &view.query(reader_did));
            index += 1;
        }
        for view in &self.goal_session_views {
            queries = queries.indexed(index, &view.query(reader_did));
            index += 1;
        }
        queries.render()
    }

    fn decode(
        &self,
        response: &serde_json::Value,
        _reader_did: &str,
    ) -> std::result::Result<Self::Rows, ViewError> {
        let node_view = NodeList::new(&self.node_did);
        let nodes = decode_view_root(&node_view, response, "node_root")?;
        let mut index = self.roots.len();
        let mut sessions = Vec::with_capacity(self.scopes.len());
        let mut scope_seeds = Vec::new();
        for (scope, session_view, seed_view) in &self.scopes {
            let session_rows = decode_view_root(session_view, response, &format!("view_{index}"))?;
            index += 1;
            let seeds = decode_view_root(seed_view, response, &format!("view_{index}"))?;
            index += 1;
            sessions.push((scope.clone(), session_rows));
            scope_seeds.extend(seeds);
        }
        let mut request_doc_rows = Vec::new();
        for view in &self.request_doc_views {
            request_doc_rows.extend(decode_view_root(view, response, &format!("view_{index}"))?);
            index += 1;
        }
        let mut goals = Vec::new();
        for view in &self.goal_doc_views {
            goals.extend(decode_view_root(view, response, &format!("view_{index}"))?);
            index += 1;
        }
        for view in &self.goal_session_views {
            goals.extend(decode_view_root(view, response, &format!("view_{index}"))?);
            index += 1;
        }
        Ok(PartialReadDecoded {
            nodes,
            sessions,
            scope_seeds,
            request_doc_rows,
            goals,
            response: response.clone(),
            root_start_index: 0,
        })
    }
}

/// The rows of `read` alone, as the node snapshot reads them.
pub async fn load_partial_read_on(
    access: &ConfigAccess,
    node_did: &str,
    read: &PartialRead,
) -> std::result::Result<ClientStore, SnapshotReadError> {
    let batch = PartialReadBatch::new(node_did, read);
    let decoded = access
        .read_views(&batch)
        .await
        .map_err(anyhow::Error::from)?;
    selected_node_root(!decoded.nodes.is_empty())?;
    let mut rows = ClientStoreRows::default();
    if read.roots.contains(&CollectionRoot::Nodes) {
        <root::Nodes as Root>::store(decoded.nodes, &mut rows)?;
    }
    let reader_did = "";
    for (offset, root) in batch.roots.iter().enumerate() {
        root.decode_into(
            &decoded.response,
            decoded.root_start_index + offset,
            node_did,
            reader_did,
            &mut rows,
        )?;
    }
    for (scope, session_rows) in decoded.sessions {
        rows.sessions.extend(
            session_rows
                .into_iter()
                .map(|row| row.session)
                .filter(|session| session.requester_did == scope.requester_did),
        );
    }
    let mut seeds = decoded.scope_seeds;
    seeds.extend(decoded.request_doc_rows);
    if !seeds.is_empty() || !rows.sessions.is_empty() {
        rows.requests =
            complete_access_snapshot_requests(access, node_did, &rows.sessions, &[], seeds).await?;
    }
    rows.goals.extend(decoded.goals);
    Ok(ClientStore::from_rows(rows))
}

/// `current` with the rows of `read`'s roots, session scopes, request docs,
/// and goal patches replaced or upserted by `incoming`'s, every other row kept.
pub fn replace_partial_read(
    current: &ClientStore,
    read: &PartialRead,
    incoming: ClientStore,
) -> ClientStore {
    let sessions = incoming.sessions.clone();
    let requests = incoming.requests.clone();
    let goals = incoming.goals.clone();
    let mut replaced = replace_collection_roots(current, &read.roots, incoming);
    if !read.scopes.is_empty() {
        let mut scope_requests = Vec::new();
        let mut doc_requests = Vec::new();
        for row in requests {
            if read
                .scopes
                .iter()
                .any(|scope| request_in_scope(&row, scope))
            {
                scope_requests.push(row);
            } else {
                doc_requests.push(row);
            }
        }
        replaced = replaced.replace_session_scopes(&read.scopes, sessions, scope_requests);
        if !read.request_docs.is_empty() && !doc_requests.is_empty() {
            replaced = replaced.patch_requests(doc_requests);
        }
    } else if !read.request_docs.is_empty() && !requests.is_empty() {
        replaced = replaced.patch_requests(requests);
    }
    if !read.roots.contains(&CollectionRoot::Goals)
        && (!read.goal_sessions.is_empty() || !goals.is_empty())
    {
        replaced = replaced.patch_goals(&read.goal_sessions, goals);
    }
    replaced
}
