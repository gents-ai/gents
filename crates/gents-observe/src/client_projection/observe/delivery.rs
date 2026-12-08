use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use anyhow::{Context, Result};
use gents_protocol::session::SessionScope;

use super::{ObservedStore, ObserverMetrics};
use crate::client_projection::query::{
    is_transcript_content_collection, CollectionRoot, PartialRead,
};

/// `ObserverResync.Change`: what a delivered change is, by its collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Change {
    ToolControl,
    Transcript,
    ToolCall,
    Collection,
    SessionScope,
    RequestDocs,
    Node,
}

impl Change {
    fn of(collection: &str, root: Option<CollectionRoot>, target: Option<&ScopedTarget>) -> Self {
        match collection {
            "AgentToolControl" | "AgentToolControlClaim" => Self::ToolControl,
            gents_protocol::schemas::AGENT_TOOL_CALL_NAME => Self::ToolCall,
            _ if is_transcript_content_collection(collection) => Self::Transcript,
            gents_protocol::schemas::AGENT_REQUEST_NAME => match target {
                Some(ScopedTarget::SessionScopes(_)) => Self::SessionScope,
                Some(ScopedTarget::RequestDocs(_)) => Self::RequestDocs,
                _ => Self::Node,
            },
            gents_protocol::schemas::AGENT_SESSION_NAME => match target {
                Some(ScopedTarget::SessionScopes(_)) => Self::SessionScope,
                _ => Self::Node,
            },
            gents_protocol::schemas::GOAL_NAME => match target {
                Some(ScopedTarget::GoalDocs(_) | ScopedTarget::GoalSessions(_)) => {
                    Self::RequestDocs
                }
                _ if root.is_some() => Self::Collection,
                _ => Self::Node,
            },
            _ if root.is_some() => Self::Collection,
            _ => Self::Node,
        }
    }
}

enum ScopedTarget {
    SessionScopes(BTreeSet<SessionScope>),
    RequestDocs(BTreeMap<String, SessionScope>),
    GoalDocs(BTreeMap<String, String>),
    GoalSessions(BTreeSet<String>),
}

impl ScopedTarget {
    fn session_scopes(&self, node_did: &str) -> BTreeSet<SessionScope> {
        match self {
            Self::SessionScopes(scopes) => scopes.clone(),
            Self::RequestDocs(docs) => docs.values().cloned().collect(),
            Self::GoalDocs(docs) => docs
                .values()
                .map(|session_id| SessionScope {
                    node_did: node_did.to_owned(),
                    session_id: session_id.clone(),
                    requester_did: None,
                })
                .collect(),
            Self::GoalSessions(sessions) => sessions
                .iter()
                .map(|session_id| SessionScope {
                    node_did: node_did.to_owned(),
                    session_id: session_id.clone(),
                    requester_did: None,
                })
                .collect(),
        }
    }

    /// The partial read of the scopes or documents the change names.
    fn read(self) -> PartialRead {
        match self {
            Self::SessionScopes(scopes) => PartialRead {
                scopes,
                ..Default::default()
            },
            Self::RequestDocs(request_docs) => PartialRead {
                request_docs,
                ..Default::default()
            },
            Self::GoalDocs(goal_docs) => PartialRead {
                goal_docs,
                ..Default::default()
            },
            Self::GoalSessions(goal_sessions) => PartialRead {
                goal_sessions,
                ..Default::default()
            },
        }
    }
}

fn nonempty_text(row: &serde_json::Value, field: &str) -> Option<String> {
    match row.get(field) {
        Some(serde_json::Value::String(value)) if !value.trim().is_empty() => Some(value.clone()),
        _ => None,
    }
}

fn scoped_target(
    node_did: &str,
    collection: &str,
    rows: &[serde_json::Value],
) -> Option<ScopedTarget> {
    if rows.is_empty() {
        return None;
    }
    match collection {
        gents_protocol::schemas::AGENT_SESSION_NAME => {
            let scopes = rows
                .iter()
                .map(|row| {
                    let deleted = row.get("_deleted").and_then(serde_json::Value::as_bool);
                    if deleted != Some(false) {
                        return None;
                    }
                    Some(SessionScope {
                        node_did: node_did.to_owned(),
                        session_id: nonempty_text(row, "session_id")?,
                        requester_did: nonempty_text(row, "requester_did"),
                    })
                })
                .collect::<Option<BTreeSet<_>>>()?;
            (!scopes.is_empty()).then_some(ScopedTarget::SessionScopes(scopes))
        }
        gents_protocol::schemas::AGENT_REQUEST_NAME => {
            let any_triggered = rows.iter().any(|row| {
                row.get("caused_by_trigger_id")
                    .is_some_and(|trigger| !trigger.is_null())
            });
            if any_triggered {
                let docs = rows
                    .iter()
                    .map(|row| {
                        let deleted = row.get("_deleted").and_then(serde_json::Value::as_bool);
                        if deleted != Some(false) {
                            return None;
                        }
                        let doc_id = nonempty_text(row, "_docID")?;
                        let scope = SessionScope {
                            node_did: node_did.to_owned(),
                            session_id: nonempty_text(row, "session_id")?,
                            requester_did: nonempty_text(row, "requester_did"),
                        };
                        Some((doc_id, scope))
                    })
                    .collect::<Option<BTreeMap<_, _>>>()?;
                (!docs.is_empty()).then_some(ScopedTarget::RequestDocs(docs))
            } else {
                let scopes = rows
                    .iter()
                    .map(|row| {
                        let deleted = row.get("_deleted").and_then(serde_json::Value::as_bool);
                        if deleted != Some(false) {
                            return None;
                        }
                        Some(SessionScope {
                            node_did: node_did.to_owned(),
                            session_id: nonempty_text(row, "session_id")?,
                            requester_did: nonempty_text(row, "requester_did"),
                        })
                    })
                    .collect::<Option<BTreeSet<_>>>()?;
                (!scopes.is_empty()).then_some(ScopedTarget::SessionScopes(scopes))
            }
        }
        gents_protocol::schemas::GOAL_NAME => {
            let all_live = rows
                .iter()
                .all(|row| row.get("_deleted").and_then(serde_json::Value::as_bool) == Some(false));
            if all_live {
                let docs = rows
                    .iter()
                    .map(|row| {
                        let doc_id = nonempty_text(row, "_docID")?;
                        let session_id = nonempty_text(row, "session_id")?;
                        Some((doc_id, session_id))
                    })
                    .collect::<Option<BTreeMap<_, _>>>()?;
                return (!docs.is_empty()).then_some(ScopedTarget::GoalDocs(docs));
            }
            let all_deleted = rows
                .iter()
                .all(|row| row.get("_deleted").and_then(serde_json::Value::as_bool) == Some(true));
            if all_deleted {
                let sessions = rows
                    .iter()
                    .map(|row| nonempty_text(row, "session_id"))
                    .collect::<Option<BTreeSet<_>>>()?;
                return (!sessions.is_empty()).then_some(ScopedTarget::GoalSessions(sessions));
            }
            None
        }
        _ => None,
    }
}

/// `ObserverResync.Delivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Delivery {
    InvalidateTranscript,
    InvalidateProvenance,
    ReloadCollection,
    ReloadSessionScope,
    ReloadRequestDocs,
    Resync,
}

/// `ObserverResync.deliver`.
pub(super) fn route(change: Change) -> Delivery {
    match change {
        Change::ToolControl | Change::Transcript => Delivery::InvalidateTranscript,
        Change::ToolCall => Delivery::InvalidateProvenance,
        Change::Collection => Delivery::ReloadCollection,
        Change::SessionScope => Delivery::ReloadSessionScope,
        Change::RequestDocs => Delivery::ReloadRequestDocs,
        Change::Node => Delivery::Resync,
    }
}

/// What to read again for a delivered change (`ObserverResync.deliver`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reread {
    Transcript,
    Provenance,
    /// The collections, session scopes or documents the change names.
    Partial(PartialRead),
    Node,
}

/// What one subscription envelope from `node_did`'s runtime asks to read
/// again, as `deliver` routes it.
pub fn reread(node_did: &str, collection: &str, envelope: &serde_json::Value) -> Result<Reread> {
    let rows = changed_rows(collection, envelope)?;
    let root = CollectionRoot::of(collection);
    let target = scoped_target(node_did, collection, rows);
    let read = match (route(Change::of(collection, root, target.as_ref())), target) {
        (Delivery::InvalidateTranscript, _) => return Ok(Reread::Transcript),
        (Delivery::InvalidateProvenance, _) => return Ok(Reread::Provenance),
        (Delivery::Resync, _) => return Ok(Reread::Node),
        (Delivery::ReloadCollection, _) => PartialRead {
            roots: root.into_iter().collect(),
            ..Default::default()
        },
        (Delivery::ReloadSessionScope | Delivery::ReloadRequestDocs, Some(target)) => target.read(),
        (Delivery::ReloadSessionScope | Delivery::ReloadRequestDocs, None) => {
            anyhow::bail!("a scoped change names its target")
        }
    };
    Ok(Reread::Partial(read))
}

fn changed_rows<'a>(
    collection: &str,
    envelope: &'a serde_json::Value,
) -> Result<&'a [serde_json::Value]> {
    if envelope
        .get("errors")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|errors| !errors.is_empty())
    {
        anyhow::bail!("runtime GraphQL subscription returned errors");
    }
    envelope
        .get("data")
        .and_then(|data| data.get(collection))
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .context("runtime subscription omitted selected root")
}

/// Applies one subscription envelope from the runtime of `store`'s node. A
/// document change is a request event of that node's store
/// (`ClientDataPublication.requestEvent`): it rejects the store's patches read
/// before it and queues a fresh read of its collection or of the node, but
/// leaves every reload in flight to publish, so a steady event stream cannot
/// keep rows from catching up.
pub(super) fn deliver(
    store: &ObservedStore,
    metrics: &ObserverMetrics,
    collection: &str,
    envelope: &serde_json::Value,
) -> Result<()> {
    let rows = changed_rows(collection, envelope)?;
    metrics
        .events_received
        .fetch_add(rows.len() as u64, Ordering::Relaxed);
    let root = CollectionRoot::of(collection);
    let target = scoped_target(store.node_did(), collection, rows);
    let change = Change::of(collection, root, target.as_ref());
    match route(change) {
        Delivery::InvalidateTranscript => {
            store.invalidate_projection(false);
            if change == Change::Transcript {
                metrics
                    .transcript_invalidations
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        Delivery::InvalidateProvenance => {
            store.invalidate_projection(true);
            metrics
                .transcript_invalidations
                .fetch_add(1, Ordering::Relaxed);
        }
        Delivery::ReloadCollection => {
            let root = root.context("a collection change names its snapshot root")?;
            store.observe_collection_event(root);
            store.request_collection_reload(root);
        }
        Delivery::ReloadSessionScope => {
            let Some(ScopedTarget::SessionScopes(scopes)) = target else {
                anyhow::bail!("a session scope change names its session scope");
            };
            store.observe_scope_event(&scopes);
            store.request_session_reload(scopes);
        }
        Delivery::ReloadRequestDocs => {
            let target = target.context("a doc patch change names its target documents")?;
            let scopes = target.session_scopes(store.node_did());
            store.observe_scope_event(&scopes);
            match target {
                ScopedTarget::RequestDocs(docs) => store.request_request_doc_reload(docs),
                ScopedTarget::GoalDocs(docs) => store.request_goal_doc_reload(docs),
                ScopedTarget::GoalSessions(sessions) => store.request_goal_session_reload(sessions),
                ScopedTarget::SessionScopes(_) => {
                    anyhow::bail!("unexpected session scope target in request doc reload")
                }
            }
        }
        Delivery::Resync => {
            store.observe_request_event();
            store.request_resync();
        }
    }
    Ok(())
}

#[cfg(test)]
mod conformance {
    #[test]
    fn deliver_matches_lean() {
        gents_lean_vocab::families::observer_resync_deliver::replay(|i| super::route(i.change));
    }
}
