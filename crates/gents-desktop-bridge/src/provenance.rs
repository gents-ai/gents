use std::collections::BTreeMap;
use std::sync::Arc;

use crate::client_runtime::ClientRuntime;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_protocol::session::SessionScope;
use gents_protocol::tool_names::is_session_message_row;
use gents_session::session::origin::{
    group_caused, lineage, single_caused, starting_request, SessionLink,
};
use gents_store::config_client::ConfigAccess;
use serde_json::Value;

use crate::types::{
    CausedCallView, CausedRequestView, DesktopSessionProvenanceRequest, LinkedSessionView,
    SessionProvenanceView, TurnSenderView,
};

pub async fn session_provenance_request(
    core: &Arc<ClientRuntime>,
    request: DesktopSessionProvenanceRequest,
) -> Result<SessionProvenanceView, String> {
    let node_did = request
        .node_did
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or("no node selected; pass nodeDid explicitly")?;
    session_provenance(
        core,
        SessionScope {
            node_did,
            session_id: request.session_id,
            requester_did: request.requester_did,
        },
    )
    .await
}

pub async fn session_provenance(
    core: &Arc<ClientRuntime>,
    scope: SessionScope,
) -> Result<SessionProvenanceView, String> {
    let fail = |error: anyhow::Error| format!("session provenance: {error:#}");
    let access = crate::snapshot::node_reads(core, &scope.node_did).map_err(fail)?;
    let lineage = lineage(&access, &scope).await.map_err(fail)?;
    let calls = caused_calls(&access, &scope).await.map_err(fail)?;
    let opening_request_id = match &lineage.started_by {
        Some(started_by) => opening_request(
            &access,
            &SessionLink {
                scope: scope.clone(),
                cause_request_doc_id: started_by.cause_request_doc_id.clone(),
            },
        )
        .await
        .map_err(fail)?
        .map(|row| row.request_id),
        None => None,
    };
    let related_sessions =
        related_session_metadata(&access, lineage.started.iter().chain(&lineage.sent))
            .await
            .map_err(fail)?;
    let senders = turn_senders(&lineage);
    let link = |link: &SessionLink| LinkedSessionView {
        node_did: link.scope.node_did.clone(),
        session_id: link.scope.session_id.clone(),
        requester_did: link.scope.requester_did.clone(),
        cause_request_doc_id: link.cause_request_doc_id.clone(),
    };
    Ok(SessionProvenanceView {
        session_id: scope.session_id.clone(),
        started_by: lineage.started_by.as_ref().map(link),
        started: lineage.started.iter().map(link).collect(),
        sent: lineage.sent.iter().map(link).collect(),
        received: lineage.received.iter().map(link).collect(),
        senders: senders
            .into_iter()
            .map(|(request_id, sender)| TurnSenderView {
                request_id,
                sender: link(sender),
            })
            .collect(),
        opening_request_id,
        calls,
        related_sessions: Some(related_sessions),
    })
}

fn text(row: &Value, field: &str) -> Option<String> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// The request that opened `link.scope`'s session from `link`'s cause, as
/// `gents::session::origin::starting_request` selects it (C7, Lean
/// `DurableLineage.openingRequest`); `session_provenance` and the lineage
/// cases both read it here.
async fn opening_request(
    access: &ConfigAccess,
    link: &SessionLink,
) -> anyhow::Result<Option<AgentRequestRow>> {
    starting_request(access, link).await
}

async fn caused_calls(
    access: &ConfigAccess,
    scope: &SessionScope,
) -> anyhow::Result<Vec<CausedCallView>> {
    let own = access
        .read_view(&gents_session::views::requests::RequestDocIds(
            gents_session::views::requests::RequestRows::new(
                gents_session::views::transcript::Scope::Session(scope.clone()),
            )
            .public(),
        ))
        .await?;
    let own_doc_ids = own.into_iter().map(|row| row.doc_id).collect::<Vec<_>>();
    if own_doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let states = access
        .read_view(&gents_session::views::requests::CausedRequests::new(
            own_doc_ids,
        ))
        .await?
        .into_iter()
        .map(|row| {
            let mut value = serde_json::to_value(&row)?;
            value["_docID"] = row.doc_id.map(Value::String).unwrap_or(Value::Null);
            Ok(value)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let caused = group_caused(&states);
    if caused.is_empty() {
        return Ok(Vec::new());
    }
    let call_doc_ids = caused.keys().cloned().collect::<Vec<_>>();
    let mut calls = Vec::new();
    for batch in call_doc_ids.chunks(128) {
        let mut view = gents_session::views::transcript::ToolCallRows::new(
            gents_session::views::transcript::Scope::Session(scope.clone()),
        );
        view.document_ids = Some(batch.to_vec());
        calls.extend(
            access
                .read_view(&view)
                .await?
                .into_iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    project_caused_calls(&states, &calls)
}

/// Each tool call's view of the requests it caused, from the caused request
/// rows and the calls they name: a session-message call shows its one
/// unambiguous request, any other call every request it caused.
pub(crate) fn project_caused_calls(
    states: &[Value],
    calls: &[Value],
) -> anyhow::Result<Vec<CausedCallView>> {
    let caused = group_caused(states);
    let state_of = states
        .iter()
        .filter_map(|row| Some((text(row, "_docID")?, row)))
        .map(|(doc_id, row)| {
            let state = text(row, "lifecycle_state")
                .map(|state| RequestLifecycleState::parse(&state))
                .transpose()?;
            Ok((doc_id, state))
        })
        .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
    Ok(calls
        .iter()
        .filter_map(|call| {
            let requests = caused.get(&text(call, "_docID")?)?;
            let session_message = is_session_message_row(
                &text(call, "tool_name")?,
                call["await_mode"].as_str().unwrap_or("background"),
            );
            let shown = if session_message {
                single_caused(requests.clone()).into_iter().collect()
            } else {
                requests.clone()
            };
            Some((call, shown))
        })
        .flat_map(|(call, shown)| {
            let state_of = &state_of;
            shown.into_iter().filter_map(move |request| {
                let lifecycle_state = *state_of.get(&request.request_doc_id)?;
                Some(CausedCallView {
                    request_id: text(call, "request_id")?,
                    tool_call_id: text(call, "tool_call_id")?,
                    caused: CausedRequestView {
                        request_id: request.request_id,
                        node_did: request.scope.node_did,
                        session_id: request.scope.session_id,
                        requester_did: request.scope.requester_did,
                        lifecycle_state,
                        created_at: Some(request.created_at),
                    },
                })
            })
        })
        .collect())
}

fn turn_senders(
    lineage: &gents_session::session::origin::SessionLineage,
) -> Vec<(String, &SessionLink)> {
    let links = lineage
        .started_by
        .iter()
        .chain(lineage.received.iter())
        .collect::<Vec<_>>();
    if links.is_empty() {
        return Vec::new();
    }
    lineage
        .request_causes
        .iter()
        .filter_map(|request| {
            let sender = links
                .iter()
                .find(|link| link.cause_request_doc_id == request.cause_request_doc_id)
                .or_else(|| {
                    let cause_scope = request.cause_scope.as_ref()?;
                    links.iter().find(|link| link.scope == *cause_scope)
                })?;
            Some((request.request_id.clone(), *sender))
        })
        .collect()
}

/// Read headers, never transcripts or retained images, for the canonical links.
async fn related_session_metadata<'a>(
    access: &ConfigAccess,
    links: impl Iterator<Item = &'a SessionLink>,
) -> anyhow::Result<Vec<crate::types::SessionSummary>> {
    let mut scopes =
        BTreeMap::<String, std::collections::BTreeSet<(String, Option<String>)>>::new();
    for link in links {
        scopes
            .entry(link.scope.node_did.clone())
            .or_default()
            .insert((
                link.scope.session_id.clone(),
                link.scope.requester_did.clone(),
            ));
    }
    let mut result = Vec::new();
    for (node, scopes) in scopes {
        let selected = scopes
            .iter()
            .map(|(session_id, requester_did)| SessionScope {
                node_did: node.clone(),
                session_id: session_id.clone(),
                requester_did: requester_did.clone(),
            })
            .collect::<Vec<_>>();
        for selected in selected.chunks(128) {
            let sessions = access
                .read_view(&gents_session::views::ScopedSessions {
                    scopes: selected.to_vec(),
                    include_archived: true,
                })
                .await?
                .into_iter()
                .map(|row| row.session)
                .collect::<Vec<_>>();
            result.extend(crate::snapshot::session_summaries(
                &sessions,
                &[],
                &node,
                &[],
                &[],
            ));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn generated_plugin_job_lineage_cases_drive_desktop_opening_request() {
        let did = "did:test:node";
        for case in gents_lean_vocab::families::plugin_job_lineage_opening::cases() {
            let dir = tempfile::tempdir().unwrap();
            let node = Arc::new(
                gents_store::test_support::node_builder()
                    .data_path(dir.path().join("node"))
                    .build()
                    .await
                    .unwrap(),
            );
            gents_store::schema::ensure_runtime_schemas(node.as_ref())
                .await
                .unwrap();
            let mut seed = serde_json::to_value(&case.input).unwrap();
            for row in seed["rows"].as_array_mut().unwrap() {
                let doc_id = row.as_object_mut().unwrap().remove("doc_id").unwrap();
                row["_docID"] = doc_id;
            }
            let ids =
                gents_session::test_support::lineage_fixtures::seed_lineage_case(&node, &seed, did)
                    .await;
            let model_ids = ids
                .iter()
                .map(|(model, native)| (native.clone(), model.clone()))
                .collect::<std::collections::BTreeMap<_, _>>();
            let access = ConfigAccess::local(node.clone());
            let mut openings = Vec::new();
            for query in &case.input.queries {
                let cause = query.cause_request_doc_id.as_str();
                let link = SessionLink {
                    scope: SessionScope {
                        node_did: did.into(),
                        session_id: query.session_id.clone(),
                        requester_did: Some(did.into()),
                    },
                    cause_request_doc_id: ids.get(cause).cloned().unwrap_or(cause.into()),
                };
                let found = opening_request(&access, &link)
                    .await
                    .unwrap()
                    .and_then(|row| row.doc_id);
                openings
                    .push(found.map(|native| model_ids.get(&native).cloned().unwrap_or(native)));
            }
            node.shutdown().await.unwrap();
            case.check(openings);
        }
    }
}
