//! Removes closed sessions with everything filed under them.

use futures::future::BoxFuture;
use gents_protocol::document_query::Rendered;
use gents_protocol::graphql::{
    escape_graphql_string, validate_collection_identifier, validate_graphql_name,
};
use gents_protocol::operations::session::{
    RetentionPlanInput, SessionOperationError, SessionRemoval, SessionRemovalInput,
    SESSION_REMOVAL_PATH,
};
use gents_protocol::schemas;
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};

const BATCH: usize = 200;
/// Sessions closed at a time; an interrupted run leaves at most these closed.
const GROUP: usize = 20;
const RESPONSE_LIMIT: usize = 64 * 1024;

/// The collections filed under `parent` and the field that files them there,
/// read from the SDL so that a new collection cannot be forgotten.
fn filed_under(parent: &str) -> Vec<(&'static str, String)> {
    schemas::ALL_COLLECTION_NAMES
        .iter()
        .zip(schemas::ALL)
        .filter(|(name, _)| **name != parent)
        .filter_map(|(name, sdl)| {
            sdl.lines().find_map(|line| {
                let (field, kind) = line.trim().split_once(':')?;
                (kind.split_whitespace().next() == Some(parent)
                    && kind.contains("@policy(relation:"))
                .then(|| (*name, format!("_{field}ID")))
            })
        })
        .collect()
}

/// `caller` decides and lists, so its own rights bound the removal; `node`
/// holds the permission to purge. Kept sessions are opened again first. The
/// node runs one removal at a time: a session opened late would take a request
/// that another removal then loses.
pub async fn remove_closed(
    caller: &ConfigAccess,
    node: &ConfigAccess,
    input: &RetentionPlanInput,
    session_ids: &[String],
) -> Result<SessionRemoval, SessionOperationError> {
    let confirmed = caller
        .transact_readonly("session.confirm_removal", |txn| {
            Box::pin(async move {
                let Some(decided) = super::retention::decide_in_txn(txn, input).await? else {
                    return Ok::<_, anyhow::Error>(None);
                };
                let mut named = Vec::new();
                for session in decided {
                    if session_ids.contains(&session.row.session_id) {
                        let open =
                            crate::session::interrupt_marker::read_in_txn(txn, &session.doc_id)
                                .await?
                                .is_some();
                        named.push((session.doc_id, session.row, open));
                    }
                }
                Ok(Some(named))
            })
        })
        .await
        .map_err(SessionOperationError::passthrough)?
        .ok_or_else(|| SessionOperationError::NodeAdministratorRequired {
            node_did: input.node_did.clone(),
        })?;
    let mut removal = SessionRemoval::default();
    let mut closed = Vec::new();
    let mut kept = Vec::new();
    for (doc_id, row, open) in confirmed {
        // The caller may see no guard because it may not read it; the node reads every one.
        if open || !row.delete || open_for_node(node, &doc_id).await? {
            kept.push(doc_id);
            removal.kept.push(row.session_id);
        } else {
            closed.push((doc_id, row.session_id));
        }
    }
    super::retention::reopen(caller, &kept).await?;
    for (doc_id, session_id) in closed {
        let session = [doc_id];
        // The session goes last: while it exists, an interrupted removal finds its rest again.
        purge_under(caller, node, schemas::AGENT_SESSION_NAME, &session)
            .await
            .map_err(SessionOperationError::passthrough)?;
        node.purge_documents(schemas::AGENT_SESSION_NAME, &session)
            .await
            .map_err(SessionOperationError::passthrough_error)?;
        removal.removed.push(session_id);
    }
    Ok(removal)
}

async fn open_for_node(
    node: &ConfigAccess,
    session_doc_id: &str,
) -> Result<bool, SessionOperationError> {
    node.transact_readonly("session.confirm_closed", |txn| {
        Box::pin(async move {
            let marker = crate::session::interrupt_marker::read_in_txn(txn, session_doc_id).await?;
            Ok::<_, anyhow::Error>(marker.is_some())
        })
    })
    .await
    .map_err(SessionOperationError::passthrough)
}

/// Closes and removes the named sessions through the running node. After an
/// error the current group stays closed, and the next run removes the rest.
pub async fn remove(
    access: &ConfigAccess,
    endpoint: &GraphqlEndpoint,
    input: &RetentionPlanInput,
    session_ids: &[String],
) -> Result<SessionRemoval, SessionOperationError> {
    let mut total = SessionRemoval::default();
    for group in session_ids.chunks(GROUP) {
        let closed = super::retention::close_finished(access, input, group).await?;
        let mut answer = SessionRemoval::default();
        if !closed.is_empty() {
            let request = SessionRemovalInput {
                node_did: input.node_did.clone(),
                older_than_secs: input.older_than_secs,
                session_ids: closed,
            };
            answer = gents_store::config_client::post_runtime_json(
                endpoint,
                SESSION_REMOVAL_PATH,
                &request,
                RESPONSE_LIMIT,
            )
            .await
            .map_err(SessionOperationError::passthrough_error)?;
        }
        let kept = group.iter().filter(|id| !answer.removed.contains(id));
        total.kept.extend(kept.cloned());
        total.removed.extend(answer.removed);
    }
    Ok(total)
}

fn purge_under<'a>(
    caller: &'a ConfigAccess,
    node: &'a ConfigAccess,
    parent: &'a str,
    parents: &'a [String],
) -> BoxFuture<'a, anyhow::Result<()>> {
    Box::pin(async move {
        for (collection, field) in filed_under(parent) {
            loop {
                let ids = filed_ids(caller, collection, &field, parents).await?;
                if ids.is_empty() {
                    break;
                }
                purge_under(caller, node, collection, &ids).await?;
                let purged = node.purge_documents(collection, &ids).await?;
                anyhow::ensure!(
                    purged > 0,
                    "{collection} rows of a session cannot be purged"
                );
            }
        }
        Ok(())
    })
}

async fn filed_ids(
    caller: &ConfigAccess,
    collection: &str,
    field: &str,
    parents: &[String],
) -> anyhow::Result<Vec<String>> {
    if parents.is_empty() {
        return Ok(Vec::new());
    }
    validate_collection_identifier(collection)?;
    validate_graphql_name(field)?;
    let values = parents
        .iter()
        .map(|parent| format!("\"{}\"", escape_graphql_string(parent)))
        .collect::<Vec<_>>();
    let (operator, value) = match values.as_slice() {
        [single] => ("_eq", single.clone()),
        several => ("_in", format!("[{}]", several.join(", "))),
    };
    let read = Rendered {
        document: format!(
            "query {{ {collection}(filter: {{ {field}: {{ {operator}: {value} }} }}, limit: {BATCH}) {{ _docID }} }}"
        ),
        variables: serde_json::json!({}),
    };
    // A partial answer would leave rows behind that nobody finds again.
    let response = caller.read_for_decision(&read).await?;
    let rows = response["data"][collection]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("{collection} answered without rows"))?;
    rows.iter()
        .map(|row| {
            row["_docID"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("{collection} row has no document id"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::filed_under;

    #[test]
    fn every_collection_that_names_a_session_as_its_parent_is_removed_with_it() {
        let children = filed_under("AgentSession");
        for expected in [
            "AgentRequest",
            "AgentMessage",
            "AgentToolCall",
            "SessionAccessGrant",
        ] {
            assert!(
                children
                    .iter()
                    .any(|(name, field)| *name == expected && field == "_filed_underID"),
                "{expected}: {children:?}"
            );
        }
        assert_eq!(
            filed_under("AgentRequest"),
            [("AgentRequestRetryBudget", "_requestID".to_owned())]
        );
        assert!(!children.iter().any(|(name, _)| *name == "AgentMemory"));
    }
}
