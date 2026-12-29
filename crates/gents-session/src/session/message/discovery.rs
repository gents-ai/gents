use std::sync::Arc;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_protocol::session::AgentSession;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::target::session_target_allowed;
use crate::session::origin::SessionLineage;
use gents_documents::AgentToolConfig;
use gents_protocol::session::SessionScope;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

const PAGE_SIZE: usize = 100;
const SCAN_PAGES: usize = 10;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSessionListArgs {
    pub filter: Option<SessionFilter>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionFilter {
    pub agent: Option<String>,
    #[serde(default)]
    pub include_archived: bool,
    pub status: Option<String>,
    pub relationship: Option<String>,
    pub caused_by_trigger_id: Option<String>,
    pub caused_by_correlation: Option<String>,
    pub created_after: Option<String>,
    pub updated_after: Option<String>,
}

impl AgentSessionListArgs {
    pub fn validate(&self) -> Result<()> {
        if let Some(limit) = self.limit {
            anyhow::ensure!(
                (1..=100).contains(&limit),
                "limit must be between 1 and 100"
            );
        }
        if let Some(filter) = &self.filter {
            if let Some(status) = &filter.status {
                anyhow::ensure!(
                    matches!(status.as_str(), "busy" | "idle"),
                    "status must be busy or idle"
                );
            }
            if let Some(relationship) = &filter.relationship {
                anyhow::ensure!(
                    matches!(
                        relationship.as_str(),
                        "started_by_you"
                            | "started_you"
                            | "messaged"
                            | "messaged_you"
                            | "same_node"
                            | "allowed_target"
                    ),
                    "invalid relationship"
                );
            }
            for time in [&filter.created_after, &filter.updated_after]
                .into_iter()
                .flatten()
            {
                chrono::DateTime::parse_from_rfc3339(time)
                    .context("time filters require RFC 3339 timestamps")?;
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    caller: SessionScopeCursor,
    filter: SessionFilter,
    doc_id: String,
    created_at: String,
    session_id: String,
    node_did: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SessionScopeCursor {
    node_did: String,
    session_id: String,
    requester_did: Option<String>,
}

impl From<&gents_protocol::row::AgentRequest> for SessionScopeCursor {
    fn from(caller: &gents_protocol::row::AgentRequest) -> Self {
        Self {
            node_did: caller.node_did.clone(),
            session_id: caller.session_id.clone(),
            requester_did: caller.requester_did.clone(),
        }
    }
}

fn quoted(value: &str) -> String {
    format!("\"{}\"", escape_graphql_string(value))
}

fn relationship(lineage: &SessionLineage, scope: &SessionScope, caller_node: &str) -> &'static str {
    if lineage.started.iter().any(|link| &link.scope == scope) {
        "started_by_you"
    } else if lineage
        .started_by
        .as_ref()
        .is_some_and(|link| &link.scope == scope)
    {
        "started_you"
    } else if lineage.sent.iter().any(|link| &link.scope == scope) {
        "messaged"
    } else if lineage.received.iter().any(|link| &link.scope == scope) {
        "messaged_you"
    } else if scope.node_did == caller_node {
        "same_node"
    } else {
        "allowed_target"
    }
}

/// One listed session's send and interrupt authority (Lean
/// `DurableLineage.listedSession`, with `target_allowed` from
/// [`session_target_allowed`]): a send target keeps its own authority, the
/// caller's starter named by its verified creation receipt is listed with
/// none, and any other session is unlisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ListedSession {
    pub can_message: bool,
    pub can_interrupt: bool,
}

pub(super) fn listed_session(
    target_allowed: bool,
    verified_starter_receipt: bool,
    interrupt_allowed: bool,
) -> Option<ListedSession> {
    if target_allowed {
        Some(ListedSession {
            can_message: true,
            can_interrupt: interrupt_allowed,
        })
    } else {
        verified_starter_receipt.then_some(ListedSession {
            can_message: false,
            can_interrupt: false,
        })
    }
}

/// Whether `session_id` names the session that started `caller`'s, as its
/// verified creation receipt records it.
pub async fn is_starter(
    node: &Arc<EmbeddedNode>,
    caller: &gents_protocol::row::AgentRequest,
    session_id: &str,
) -> Result<bool> {
    let access =
        ConfigAccess::local_as(node.clone(), identity::Did::new(caller.agent_did.clone())?);
    let lineage =
        crate::session::origin::lineage(&access, &SessionScope::of_request(caller)).await?;
    Ok(lineage
        .started_by
        .is_some_and(|starter| starter.scope.session_id == session_id))
}

async fn starter_entry(
    node: &Arc<EmbeddedNode>,
    caller: &gents_protocol::row::AgentRequest,
    tools: &AgentToolConfig,
    lineage: &SessionLineage,
    filter: &SessionFilter,
) -> Result<Option<Value>> {
    let (Some(starter), Some(agent_did)) = (
        lineage.started_by.as_ref(),
        lineage.started_by_signer.as_deref(),
    ) else {
        return Ok(None);
    };
    let target_allowed = starter.scope.requester_did.as_deref() == Some(caller.agent_did.as_str())
        && super::resolve_send_target(
            node,
            &caller.node_did,
            &caller.agent_did,
            tools,
            &starter.scope.session_id,
        )
        .await?
        .is_some_and(|target| target.node_did == starter.scope.node_did);
    // A starter that is also a send target is listed by the paged scan.
    if target_allowed {
        return Ok(None);
    }
    let Some(entry) = listed_session(target_allowed, true, false) else {
        return Ok(None);
    };
    let agent_matches = |agent: &String| match tools.target(agent) {
        Some(target) => {
            target.agent_did == agent_did && target.target_node_did == starter.scope.node_did
        }
        None => agent == agent_did,
    };
    if filter.status.is_some()
        || filter.caused_by_trigger_id.is_some()
        || filter.caused_by_correlation.is_some()
        || filter.created_after.is_some()
        || filter.updated_after.is_some()
        || filter
            .relationship
            .as_ref()
            .is_some_and(|value| value != "started_you")
        || filter
            .agent
            .as_ref()
            .is_some_and(|agent| !agent_matches(agent))
    {
        return Ok(None);
    }
    let target = tools.targets.iter().find(|target| {
        target.target_node_did == starter.scope.node_did && target.agent_did == agent_did
    });
    Ok(Some(json!({
        "session_id": starter.scope.session_id, "node_did": starter.scope.node_did,
        "agent": target.map_or(agent_did, |target| target.name.as_str()), "agent_did": agent_did,
        "relationship": "started_you",
        "can_message": entry.can_message, "can_interrupt": entry.can_interrupt
    })))
}

fn last_activity(session: &AgentSession) -> &str {
    session
        .observation
        .as_ref()
        .map_or(&session.created_at, |view| &view.last_activity_at)
}

async fn matches_trigger(
    access: &ConfigAccess,
    session: &AgentSession,
    filter: &SessionFilter,
) -> Result<bool> {
    if filter.caused_by_trigger_id.is_none() && filter.caused_by_correlation.is_none() {
        return Ok(true);
    }
    let mut predicate = gents_protocol::session::filed_session_scope_filter(
        &session.node_did,
        &session.session_id,
        session.requester_did.as_deref(),
    );
    for (field, value) in [
        ("caused_by_trigger_id", &filter.caused_by_trigger_id),
        ("caused_by_correlation", &filter.caused_by_correlation),
    ] {
        if let Some(value) = value {
            predicate.push_str(&format!(", {field}: {{_eq: {}}}", quoted(value)));
        }
    }
    let response = access
        .execute(&format!(
            "{{AgentRequest(filter: {{{}}}, limit: 1) {{_docID}}}}",
            crate::session::public_request_filter(&predicate)
        ))
        .await?;
    Ok(!response["data"]["AgentRequest"]
        .as_array()
        .context("trigger query omitted request rows")?
        .is_empty())
}

pub async fn agent_session_list(
    node: &Arc<EmbeddedNode>,
    caller: &gents_protocol::row::AgentRequest,
    tools: &AgentToolConfig,
    args: &AgentSessionListArgs,
) -> Result<Value> {
    args.validate()?;
    let access =
        ConfigAccess::local_as(node.clone(), identity::Did::new(caller.agent_did.clone())?);
    let filter = args.filter.clone().unwrap_or_default();
    let created_after = filter
        .created_after
        .as_deref()
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()?;
    let updated_after = filter
        .updated_after
        .as_deref()
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()?;
    let caller_scope = SessionScopeCursor::from(caller);
    let mut cursor = args
        .cursor
        .as_deref()
        .and_then(|cursor| serde_json::from_str::<Cursor>(cursor).ok())
        .filter(|cursor| {
            cursor.caller == caller_scope
                && cursor.filter == filter
                && !cursor.doc_id.is_empty()
                && !cursor.session_id.is_empty()
                && !cursor.node_did.is_empty()
                && chrono::DateTime::parse_from_rfc3339(&cursor.created_at).is_ok()
        });
    if let Some(anchor) = &cursor {
        let rows = access
            .read_view(&crate::views::SessionPage {
                input: gents_protocol::operations::session::SessionListInput {
                    requester_did: Some(caller.agent_did.clone()),
                    include_archived: filter.include_archived,
                    ..Default::default()
                },
                doc_id: Some(anchor.doc_id.clone()),
                limit: Some(1),
                ..Default::default()
            })
            .await?;
        if !rows.iter().any(|row| {
            row.session.created_at == anchor.created_at
                && row.session.session_id == anchor.session_id
                && row.session.node_did == anchor.node_did
        }) {
            cursor = None;
        }
    }
    let lineage =
        crate::session::origin::lineage(&access, &SessionScope::of_request(caller)).await?;
    let limit = args.limit.unwrap_or(20);
    // The starter heads the first page outside `limit`: it has no row in the
    // caller's requester scope to anchor a cursor on.
    let starter = match &cursor {
        None => starter_entry(node, caller, tools, &lineage, &filter).await?,
        Some(_) => None,
    };
    let mut result = Vec::new();
    let mut result_scopes = Vec::new();
    let mut next_cursor = None;
    let mut exhausted = false;
    for _ in 0..SCAN_PAGES {
        let target = filter.agent.as_ref().and_then(|agent| tools.target(agent));
        let rows = access
            .read_view(&crate::views::SessionPage {
                input: gents_protocol::operations::session::SessionListInput {
                    node_did: target.map(|target| target.target_node_did.clone()),
                    requester_did: Some(caller.agent_did.clone()),
                    include_archived: filter.include_archived,
                    ..Default::default()
                },
                agent_did: filter.agent.as_ref().map(|agent| {
                    target.map_or_else(|| agent.clone(), |target| target.agent_did.clone())
                }),
                exclude_session_id: Some(caller.session_id.clone()),
                after: cursor.as_ref().map(|after| crate::views::SessionPosition {
                    created_at: after.created_at.clone(),
                    session_id: after.session_id.clone(),
                    node_did: Some(after.node_did.clone()),
                    inclusive: false,
                }),
                limit: Some(PAGE_SIZE as u64),
                ..Default::default()
            })
            .await?;
        if rows.is_empty() {
            exhausted = true;
            break;
        }
        for (index, row) in rows.iter().enumerate() {
            let session = &row.session;
            let after = Cursor {
                caller: SessionScopeCursor::from(caller),
                filter: filter.clone(),
                doc_id: row.doc_id.clone(),
                created_at: session.created_at.clone(),
                session_id: session.session_id.clone(),
                node_did: session.node_did.clone(),
            };
            next_cursor = Some(serde_json::to_string(&after)?);
            cursor = Some(after);
            // The starter outside the caller's requester scope is listed by
            // `starter_entry`, so this scan lists only send targets.
            let target_allowed =
                session_target_allowed(session, &caller.node_did, &caller.agent_did, tools);
            if !target_allowed {
                continue;
            }
            super::resolve_send_target(
                node,
                &caller.node_did,
                &caller.agent_did,
                tools,
                &session.session_id,
            )
            .await?
            .context("listed session is no longer messageable")?;
            let scope = SessionScope::from(session);
            let relation = relationship(&lineage, &scope, &caller.node_did);
            if filter
                .relationship
                .as_ref()
                .is_some_and(|value| value != relation)
            {
                continue;
            }
            if let Some(after) = &created_after {
                if &chrono::DateTime::parse_from_rfc3339(&session.created_at)? <= after {
                    continue;
                }
            }
            if let Some(after) = &updated_after {
                if &chrono::DateTime::parse_from_rfc3339(last_activity(session))? <= after {
                    continue;
                }
            }
            if !matches_trigger(&access, session, &filter).await? {
                continue;
            }
            let active = crate::request::interrupt::active_session_request_with_access(
                &access,
                &scope.session_id,
                &scope.node_did,
                scope.requester_did.as_deref(),
            )
            .await?;
            let status = if active.is_some() { "busy" } else { "idle" };
            if filter.status.as_ref().is_some_and(|value| value != status) {
                continue;
            }
            let interrupt_allowed = super::interrupt_refusal(
                node,
                &caller.agent_did,
                &SessionScope::of_request(caller),
                &scope,
            )
            .await?
            .is_none();
            let Some(listed) = listed_session(target_allowed, false, interrupt_allowed) else {
                continue;
            };
            let agent = tools
                .targets
                .iter()
                .find(|target| {
                    target.target_node_did == session.node_did
                        && target.agent_did == session.agent_did
                })
                .map_or(session.agent_did.as_str(), |target| target.name.as_str());
            result.push(json!({
                "session_id": session.session_id, "node_did": session.node_did,
                "agent": agent, "agent_did": session.agent_did,
                "title": session.title.as_ref().map(|title| &title.text),
                "relationship": relation, "status": status,
                "stopped_at": session.stopped_at,
                "request_id": active.as_ref().map(|request| &request.request_id),
                "lifecycle_state": active.as_ref().and_then(|request| request.lifecycle_state),
                "latest_request_id": Value::Null,
                "latest_request_lifecycle_state": Value::Null,
                "last_activity_at": last_activity(session),
                "can_message": listed.can_message, "can_interrupt": listed.can_interrupt
            }));
            result_scopes.push(scope);
            if result.len() == limit {
                exhausted = index + 1 == rows.len() && rows.len() < PAGE_SIZE;
                break;
            }
        }
        if result.len() == limit || rows.len() < PAGE_SIZE {
            exhausted |= rows.len() < PAGE_SIZE && result.len() < limit;
            break;
        }
    }
    populate_latest_requests(&access, &mut result, &result_scopes).await;
    result.splice(0..0, starter);
    Ok(
        json!({"ok": true, "sessions": result, "next_cursor": if exhausted { None } else { next_cursor }}),
    )
}

/// Batch-populates `latest_request_id` and `latest_request_lifecycle_state` for
/// every listed session row, grouped by `(node_did, requester_did)` so a page
/// issues batched reads instead of one query per row.
async fn populate_latest_requests(
    access: &ConfigAccess,
    rows: &mut [Value],
    scopes: &[SessionScope],
) {
    let mut grouped =
        std::collections::BTreeMap::<(String, Option<String>), Vec<(usize, String)>>::new();
    for (index, scope) in scopes.iter().enumerate() {
        grouped
            .entry((scope.node_did.clone(), scope.requester_did.clone()))
            .or_default()
            .push((index, scope.session_id.clone()));
    }
    for ((node_did, requester_did), entries) in grouped {
        let session_ids: Vec<String> = entries.iter().map(|(_, id)| id.clone()).collect();
        let mut loaded = crate::session::load_latest_requests_per_session(
            access,
            &node_did,
            &session_ids,
            Some(requester_did.as_deref()),
        )
        .await;
        for (index, session_id) in entries {
            let outcome = loaded.remove(&session_id).unwrap_or(Ok(None));
            let (latest_request_id, latest_request_lifecycle_state) =
                latest_request_fields(&session_id, outcome);
            if let Some(object) = rows[index].as_object_mut() {
                object.insert("latest_request_id".into(), latest_request_id);
                object.insert(
                    "latest_request_lifecycle_state".into(),
                    latest_request_lifecycle_state,
                );
            }
        }
    }
}

/// The `latest_request_id` and `latest_request_lifecycle_state` values of one
/// listed row. A loader error for this session leaves both `null` and is
/// logged with the session id, so one bad session never fails the listing;
/// `agent read` still reports the same error.
fn latest_request_fields(
    session_id: &str,
    loaded: Result<Option<crate::session::SessionRequestFact>>,
) -> (Value, Value) {
    match loaded {
        Ok(Some(fact)) => (
            json!(fact.observed.request_id),
            json!(fact.observed.lifecycle_state),
        ),
        Ok(None) => (Value::Null, Value::Null),
        Err(error) => {
            tracing::warn!(
                session_id,
                error = %format!("{error:#}"),
                "latest request unavailable for listed session"
            );
            (Value::Null, Value::Null)
        }
    }
}

#[cfg(test)]
mod latest_request_field_tests {
    use super::*;
    use gents_protocol::request_lifecycle::RequestLifecycleState;
    use std::io::Write;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn fields_with_log(
        loaded: Result<Option<crate::session::SessionRequestFact>>,
    ) -> ((Value, Value), String) {
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        let fields = tracing::subscriber::with_default(subscriber, || {
            latest_request_fields("listed-session", loaded)
        });
        let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        (fields, log)
    }

    #[test]
    fn a_loader_error_nulls_both_fields_and_logs_the_session() {
        let ((id, state), log) = fields_with_log(Err(anyhow::anyhow!(
            "request-head selection found duplicate logical request roots"
        )));
        assert_eq!(id, Value::Null);
        assert_eq!(state, Value::Null);
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("listed-session"), "{log}");
        assert!(log.contains("duplicate logical request roots"), "{log}");
    }

    #[test]
    fn a_loaded_request_fills_both_fields_without_a_warning() {
        let fact = crate::session::SessionRequestFact {
            node_did: "node".to_owned(),
            session_id: "listed-session".to_owned(),
            requester_did: Some("caller".to_owned()),
            agent_did: "worker".to_owned(),
            created_at: "2026-12-08T00:00:00Z".to_owned(),
            terminalized_at: None,
            hop: 0,
            observed: gents_protocol::session::SessionRequestObservation {
                request_doc_id: "doc".to_owned(),
                request_id: "request-1".to_owned(),
                lifecycle_state: RequestLifecycleState::Pending,
            },
        };
        let ((id, state), log) = fields_with_log(Ok(Some(fact)));
        assert_eq!(id, "request-1");
        assert_eq!(state, json!(RequestLifecycleState::Pending));
        assert_eq!(state, "pending");
        assert!(log.is_empty(), "{log}");

        let ((id, state), log) = fields_with_log(Ok(None));
        assert_eq!((id, state), (Value::Null, Value::Null));
        assert!(log.is_empty(), "{log}");
    }
}
