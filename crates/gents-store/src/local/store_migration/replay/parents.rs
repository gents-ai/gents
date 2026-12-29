use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::{Map, Value};

use super::ResolvedDoc;
use crate::local::store_migration::catalog::{edges_for_collection, Collection};
use crate::local::store_migration::plan::UpgradePlan;
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) fn session_parent_id(fields: &Map<String, Value>) -> Option<String> {
    fields
        .get("_filed_underID")
        .or_else(|| fields.get("session_doc_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(super) fn non_empty<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

struct ParentIndex {
    node_by_did: RapidHashMap<String, String>,
    single_node_id: Option<String>,
    agent_by_did: RapidHashMap<String, String>,
    tenant_by_key: RapidHashMap<(String, String), String>,
    workspace_by_id: RapidHashMap<String, String>,
    session_by_key: RapidHashMap<(String, String), String>,
    session_by_id_unique: RapidHashMap<String, Option<String>>,
    session_agent: RapidHashMap<String, String>,
    request_session: RapidHashMap<String, String>,
    trigger_agent: RapidHashMap<(String, String), String>,
    callback_agent: RapidHashMap<(String, String), String>,
}

fn build_parent_index(docs: &[ResolvedDoc]) -> ParentIndex {
    let mut node_by_did = RapidHashMap::new();
    let mut node_ids = Vec::new();
    let mut agent_by_did = RapidHashMap::new();
    let mut tenant_by_key = RapidHashMap::new();
    let mut workspace_by_id = RapidHashMap::new();
    let mut session_by_key = RapidHashMap::new();
    let mut session_by_id_unique: RapidHashMap<String, Option<String>> = RapidHashMap::new();
    let mut session_agent = RapidHashMap::new();
    let mut request_session = RapidHashMap::new();
    let mut trigger_agent = RapidHashMap::new();
    let mut callback_agent = RapidHashMap::new();

    for entry in docs {
        let f = &entry.doc.fields;
        match entry.doc.collection {
            Collection::Node => {
                if let Some(did) = non_empty(f, "node_did") {
                    node_by_did.insert(did.to_owned(), entry.doc.old_doc_id.clone());
                }
                node_ids.push(entry.doc.old_doc_id.clone());
            }
            Collection::Agent => {
                if let Some(did) = non_empty(f, "agent_did") {
                    agent_by_did.insert(did.to_owned(), entry.doc.old_doc_id.clone());
                }
            }
            Collection::Tenant => {
                if let (Some(nd), Some(tid)) = (non_empty(f, "node_did"), non_empty(f, "tenant_id"))
                {
                    tenant_by_key.insert(
                        (nd.to_owned(), tid.to_owned()),
                        entry.doc.old_doc_id.clone(),
                    );
                }
            }
            Collection::SourceWorkspace => {
                if let Some(wid) = non_empty(f, "workspace_id") {
                    workspace_by_id.insert(wid.to_owned(), entry.doc.old_doc_id.clone());
                }
            }
            Collection::AgentSession => {
                if let Some(sid) = non_empty(f, "session_id") {
                    if let Some(nd) = non_empty(f, "node_did") {
                        session_by_key.insert(
                            (nd.to_owned(), sid.to_owned()),
                            entry.doc.old_doc_id.clone(),
                        );
                    }
                    session_by_id_unique
                        .entry(sid.to_owned())
                        .and_modify(|slot| *slot = None)
                        .or_insert_with(|| Some(entry.doc.old_doc_id.clone()));
                }
            }
            _ => {}
        }
    }

    for entry in docs {
        let f = &entry.doc.fields;
        match entry.doc.collection {
            Collection::AgentSession => {
                let agent_id = non_empty(f, "_agentID")
                    .map(str::to_owned)
                    .or_else(|| acp_parent_of(&entry.doc.relationships, "agents"))
                    .or_else(|| {
                        non_empty(f, "agent_did")
                            .and_then(|d| agent_by_did.get(d))
                            .cloned()
                    });
                if let Some(aid) = agent_id {
                    session_agent.insert(entry.doc.old_doc_id.clone(), aid);
                }
            }
            Collection::Trigger => {
                if let (Some(nd), Some(tid), Some(ad)) = (
                    non_empty(f, "node_did").or_else(|| non_empty(f, "owner_did")),
                    non_empty(f, "trigger_id"),
                    non_empty(f, "agent_did"),
                ) {
                    if let Some(aid) = agent_by_did.get(ad) {
                        trigger_agent.insert((nd.to_owned(), tid.to_owned()), aid.clone());
                    }
                }
            }
            Collection::Callback => {
                if let (Some(nd), Some(cid), Some(ad)) = (
                    non_empty(f, "node_did").or_else(|| non_empty(f, "owner_node_did")),
                    non_empty(f, "callback_id"),
                    non_empty(f, "agent_did"),
                ) {
                    if let Some(aid) = agent_by_did.get(ad) {
                        callback_agent.insert((nd.to_owned(), cid.to_owned()), aid.clone());
                    }
                }
            }
            Collection::AgentRequest => {
                let sid = non_empty(f, "_filed_underID")
                    .or_else(|| non_empty(f, "session_doc_id"))
                    .map(str::to_owned)
                    .or_else(|| acp_parent_of(&entry.doc.relationships, "sessions"))
                    .or_else(|| lookup_session(&session_by_key, &session_by_id_unique, f));
                if let Some(sid) = sid {
                    request_session.insert(entry.doc.old_doc_id.clone(), sid);
                }
            }
            _ => {}
        }
    }

    let single_node_id = (node_ids.len() == 1).then(|| node_ids[0].clone());
    ParentIndex {
        node_by_did,
        single_node_id,
        agent_by_did,
        tenant_by_key,
        workspace_by_id,
        session_by_key,
        session_by_id_unique,
        session_agent,
        request_session,
        trigger_agent,
        callback_agent,
    }
}

/// Backfills missing parent-ID relation fields introduced in later lineages
/// (and moves `ExternalImportCursor` from `sessions` to `agent_children`).
pub(super) fn synthesize_parent_links(docs: &mut [ResolvedDoc], plan: &UpgradePlan) -> Result<()> {
    for entry in docs.iter_mut() {
        if plan.moves_external_import_cursor
            && entry.doc.collection == Collection::ExternalImportCursor
        {
            entry.doc.fields.remove("_filed_underID");
            entry
                .doc
                .relationships
                .retain(|rel| !(rel.relation == "parent" && rel.subject.starts_with("sessions:")));
        }
    }

    let index = build_parent_index(docs);

    for entry in docs.iter_mut() {
        for edge in edges_for_collection(entry.doc.collection) {
            if !edge.acp_parent {
                continue;
            }
            if non_empty(&entry.doc.fields, edge.field).is_some() {
                continue;
            }
            if let Some(parent_id) = resolve_parent_field(entry, edge.field, &index)? {
                entry
                    .doc
                    .fields
                    .insert(edge.field.to_owned(), Value::String(parent_id));
            }
        }
    }
    Ok(())
}

fn resolve_parent_field(
    entry: &ResolvedDoc,
    field: &str,
    index: &ParentIndex,
) -> Result<Option<String>> {
    let f = &entry.doc.fields;
    let rels = &entry.doc.relationships;
    let resolved = match field {
        "_nodeID" => {
            if let Some(id) = acp_parent_of(rels, "nodes") {
                Some(id)
            } else if let Some(did) = non_empty(f, "node_did") {
                let Some(id) = index.node_by_did.get(did) else {
                    return Err(StoreMigrationError::UnresolvedReference {
                        collection: entry.doc.collection_name.clone(),
                        field: "_nodeID".to_owned(),
                        old_id: did.to_owned(),
                        expected_target: "Node".to_owned(),
                    });
                };
                Some(id.clone())
            } else {
                index.single_node_id.clone()
            }
        }
        "_owning_tenantID" => acp_parent_of(rels, "tenants").or_else(|| {
            let nd = non_empty(f, "node_did")?;
            let tid = non_empty(f, "tenant_id")?;
            index
                .tenant_by_key
                .get(&(nd.to_owned(), tid.to_owned()))
                .cloned()
        }),
        "_workspaceID" => acp_parent_of(rels, "source_workspaces").or_else(|| {
            non_empty(f, "workspace_id")
                .and_then(|w| index.workspace_by_id.get(w))
                .cloned()
        }),
        "_agentID" => acp_parent_of(rels, "agents")
            .or_else(|| session_parent_id(f).and_then(|sid| index.session_agent.get(&sid).cloned()))
            .or_else(|| non_empty(f, "agent_doc_id").map(str::to_owned))
            .or_else(|| {
                non_empty(f, "agent_did")
                    .and_then(|d| index.agent_by_did.get(d))
                    .cloned()
            })
            .or_else(|| resolve_event_group_agent(f, index)),
        "_filed_underID" => acp_parent_of(rels, "sessions")
            .or_else(|| non_empty(f, "session_doc_id").map(str::to_owned))
            .or_else(|| {
                non_empty(f, "request_doc_id")
                    .and_then(|rid| index.request_session.get(rid))
                    .cloned()
            })
            .or_else(|| lookup_session(&index.session_by_key, &index.session_by_id_unique, f)),
        "_requestID" => acp_parent_of(rels, "delivered_requests")
            .or_else(|| non_empty(f, "request_doc_id").map(str::to_owned)),
        "_controlID" => acp_parent_of(rels, "goal_controls")
            .or_else(|| non_empty(f, "command_doc_id").map(str::to_owned)),
        _ => None,
    };
    Ok(resolved)
}

fn resolve_event_group_agent(fields: &Map<String, Value>, index: &ParentIndex) -> Option<String> {
    let consumer = fields.get("consumer")?.as_object()?;
    if let Some(id) = consumer
        .get("agent_doc_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(id.to_owned());
    }
    if let Some(did) = consumer.get("agent_did").and_then(Value::as_str) {
        if let Some(id) = index.agent_by_did.get(did) {
            return Some(id.clone());
        }
    }
    let nd = non_empty(fields, "node_did").unwrap_or_default();
    if let Some(tid) = consumer.get("trigger_id").and_then(Value::as_str) {
        if let Some(id) = index.trigger_agent.get(&(nd.to_owned(), tid.to_owned())) {
            return Some(id.clone());
        }
    }
    if let Some(cid) = consumer.get("callback_id").and_then(Value::as_str) {
        if let Some(id) = index.callback_agent.get(&(nd.to_owned(), cid.to_owned())) {
            return Some(id.clone());
        }
    }
    None
}

fn acp_parent_of(rels: &[acp::DocumentRelationship], expected_resource: &str) -> Option<String> {
    for rel in rels {
        if !matches!(
            rel.relation.as_str(),
            "parent" | "session" | "tenant_parent"
        ) {
            continue;
        }
        let Some((res, rest)) = rel.subject.split_once(':') else {
            continue;
        };
        if res != expected_resource || rest == "*" {
            continue;
        }
        let id = rest.split_once('#').map_or(rest, |(id, _)| id);
        if !id.is_empty() {
            return Some(id.to_owned());
        }
    }
    None
}

fn lookup_session(
    by_key: &RapidHashMap<(String, String), String>,
    unique: &RapidHashMap<String, Option<String>>,
    fields: &Map<String, Value>,
) -> Option<String> {
    let sid = non_empty(fields, "session_id")?;
    if let Some(nd) = non_empty(fields, "node_did").or_else(|| non_empty(fields, "owner_did")) {
        if let Some(id) = by_key.get(&(nd.to_owned(), sid.to_owned())) {
            return Some(id.clone());
        }
    }
    unique.get(sid).and_then(|opt| opt.clone())
}
