use std::collections::BTreeMap;

use serde::Deserialize;

use crate::runner::embedded::executor::usage::TrialRows;
use crate::runner::progress::SessionContextUsage;
use gents_loop::provider_call::admission::CallKind;
use gents_protocol::request_admission::RequestPurpose;

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct ContextEventRow {
    #[serde(default)]
    pub(super) node_did: Option<String>,
    #[serde(default)]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    pub(super) requester_did: Option<String>,
}

pub(super) fn session_contexts(
    rows: &TrialRows,
    compactions: &[ContextEventRow],
    reductions: &[ContextEventRow],
) -> Vec<SessionContextUsage> {
    let mut sessions = BTreeMap::new();
    let mut owners = BTreeMap::new();
    for request in &rows.requests {
        if request.purpose.as_deref() != Some(RequestPurpose::PUBLIC.as_str()) {
            continue;
        }
        let Some(key) = scope(
            request.node_did.as_deref(),
            request.session_id.as_deref(),
            request.requester_did.as_deref(),
        ) else {
            continue;
        };
        if request.doc_id.is_empty() {
            continue;
        }
        sessions
            .entry(key.clone())
            .or_insert_with(|| SessionContextUsage {
                node_did: key.0.clone(),
                session_id: key.1.clone(),
                requester_did: key.2.clone(),
                ..Default::default()
            });
        owners.insert(request.doc_id.as_str(), key);
    }

    let mut calls: Vec<_> = rows
        .calls
        .iter()
        .filter(|call| call.call_kind.as_deref() == Some(CallKind::Inference.as_str()))
        .collect();
    calls.sort_by_key(|call| {
        (
            call.queued_at.as_deref().unwrap_or_default(),
            call.call_seq.unwrap_or_default(),
            call.call_id.as_deref().unwrap_or_default(),
        )
    });
    for call in calls {
        let Some(owner) = call.request_doc_id.as_deref().and_then(|id| owners.get(id)) else {
            continue;
        };
        if call.node_did.as_deref() != Some(owner.0.as_str()) {
            continue;
        }
        let Some(session) = sessions.get_mut(owner) else {
            continue;
        };
        session.last_prompt_tokens = call.prompt_tokens;
        session.peak_prompt_tokens = session.peak_prompt_tokens.max(session.last_prompt_tokens);
        let accounting = call.context_accounting_json.as_deref().and_then(|encoded| {
            gents_protocol::rendered_request::ContextAccounting::parse(encoded)
                .ok()?
                .current()
        });
        session.last_estimated_input_tokens =
            accounting.as_ref().map(|a| a.estimated_input_tokens as u64);
        session.context_window = accounting.as_ref().map(|a| a.context_window as u64);
    }

    for (events, provider) in [(compactions, false), (reductions, true)] {
        for event in events {
            let Some(key) = scope(
                event.node_did.as_deref(),
                event.session_id.as_deref(),
                event.requester_did.as_deref(),
            ) else {
                continue;
            };
            if let Some(session) = sessions.get_mut(&key) {
                if provider {
                    session.provider_reductions += 1;
                } else {
                    session.session_compactions += 1;
                }
            }
        }
    }
    sessions.into_values().collect()
}

fn scope(
    node_did: Option<&str>,
    session_id: Option<&str>,
    requester_did: Option<&str>,
) -> Option<(String, String, Option<String>)> {
    let agent = node_did?;
    let session = session_id?;
    if agent.is_empty() || session.is_empty() {
        return None;
    }
    Some((
        agent.to_owned(),
        session.to_owned(),
        requester_did.map(str::to_owned),
    ))
}
